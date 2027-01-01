#include "kandelo-node/error-stack.h"
#include "kandelo-node/node-diagnostic-policy.h"

#include "mozilla/Assertions.h"
#include "mozilla/Maybe.h"
#include "mozilla/ScopeExit.h"

#include <cmath>
#include <cstdint>
#include <cstring>
#include <initializer_list>
#include <new>
#include <string>
#include <string>
#include <string_view>

#include "jsapi.h"
#include "jsfriendapi.h"

#include "js/Array.h"
#include "js/CallAndConstruct.h"
#include "js/CallArgs.h"
#include "js/CharacterEncoding.h"
#include "js/ColumnNumber.h"
#include "js/Conversions.h"
#include "js/ErrorReport.h"
#include "js/Exception.h"
#include "js/friend/ErrorMessages.h"
#include "js/friend/WindowProxy.h"
#include "js/Object.h"
#include "js/Principals.h"
#include "js/PropertyAndElement.h"
#include "js/PropertyDescriptor.h"
#include "js/Proxy.h"
#include "js/Realm.h"
#include "js/SavedFrameAPI.h"
#include "js/Stack.h"
#include "js/WeakMap.h"
#include "js/Wrapper.h"
#include "util/StringBuilder.h"
#include "vm/BytecodeUtil.h"
#include "vm/Shape.h"
#include "vm/NativeObject.h"
#include "vm/JSFunction.h"
#include "js/GlobalObject.h"
#include "vm/ErrorObject-inl.h"
#include "vm/FrameIter.h"
#include "vm/JSScript.h"
#include "vm/SavedFrame.h"
#include "kandelo-node/native-source-location.h"
#include "vm/Realm.h"

namespace kandelo::node {
namespace {

enum StateSlot { Cache, OriginalError, OriginalToString, SitePrototype,
                 PrepareCallback, BeforeFatal, AfterFatal, Binding, StateSlots };
enum CaptureSlot { SavedStack, CaptureLimit, Cached, PreparedValue, SourceFiles, CallRecords, CaptureSlots };
const JSClass kState = {"NodeErrorStackState", JSCLASS_HAS_RESERVED_SLOTS(StateSlots)};
const JSClass kCapture = {"NodeErrorStackCapture", JSCLASS_HAS_RESERVED_SLOTS(CaptureSlots)};
enum SiteSlot { SiteFrame, SiteOriginalFilename, SiteReceiver, SiteCallee,
                SiteConstructing, SiteSlots };
const JSClass kSite = {"CallSite", JSCLASS_HAS_RESERVED_SLOTS(SiteSlots)};
constexpr auto kVisible = JS::SavedFrameSelfHosted::Exclude;

JSObject* State(JSContext* cx) {
  auto owner=v8::ReadNativeEngineState(cx);auto* global=JS::CurrentGlobalOrNull(cx);
  if(!owner||!global)return nullptr;
  auto* fields=v8::ExistingContextEmbedderStorage(*owner,global);
  if(!fields)return nullptr;
  const auto state=JS::GetReservedSlot(fields,3);
  return state.isObject()?&state.toObject():nullptr;
}
bool Throw(JSContext* cx, JSExnType type, const char* code, const char* message) {
  JS::RootedObject stack(cx);
  if (!JS::CaptureCurrentStack(cx, &stack)) return false;
  JS::RootedString filename(cx, JS_NewStringCopyZ(cx, ""));
  JS::RootedString text(cx, JS_NewStringCopyZ(cx, message));
  JS::RootedValue error(cx);
  JS::Rooted<mozilla::Maybe<JS::Value>> cause(cx, mozilla::Nothing());
  if (!filename || !text || !JS::CreateError(cx, type, stack, filename, 0,
      JS::ColumnNumberOneOrigin(1), nullptr, text, cause, &error)) return false;
  JS::RootedObject object(cx, &error.toObject());
  if (code) {
    JS::RootedString name(cx, JS_NewStringCopyZ(cx, code));
    if (!name || !JS_DefineProperty(cx, object, "code", name, JSPROP_ENUMERATE)) return false;
  }
  JS_SetPendingException(cx, error); return false;
}
bool Missing(JSContext* cx, const char* message) {
  return Throw(cx, JSEXN_ERR, "ERR_KANDELO_NOT_IMPLEMENTED", message);
}
bool Limit(JSContext* cx, JS::HandleObject state, int32_t* limit) {
  JS::RootedObject current(cx, &JS::GetReservedSlot(state, OriginalError).toObject());
  JS::Rooted<mozilla::Maybe<JS::PropertyDescriptor>> descriptor(cx);
  while (current) {
    // Original V8 GetDataProperty stops at a Proxy without invoking traps.
    if (js::IsProxy(current)) { *limit = -1; return true; }
    if (!JS_GetOwnPropertyDescriptor(cx, current, "stackTraceLimit", &descriptor)) return false;
    if (descriptor.isSome()) {
      // V8 GetDataProperty does not execute accessors or coerce other values.
      *limit = -1;
      if (descriptor->isDataDescriptor() && descriptor->value().isNumber()) {
        double value = descriptor->value().toNumber();
        *limit = std::isnan(value) || value <= 0 ? 0
            : value >= INT32_MAX ? INT32_MAX : int32_t(value);
      }
      return true;
    }
    if (!JS_GetPrototype(cx, current, &current)) return false;
  }
  *limit = -1; return true;
}
bool LimitHook(JSContext* cx, JS::HandleObject newTarget, uint32_t* limit, bool* handled,
               JS::MutableHandleObject startAfter) {
  JS::RootedObject state(cx, State(cx));
  if (!state) return !JS_IsExceptionPending(cx);
  int32_t count;
  if (!Limit(cx, state, &count)) return false;
  // V8 builds an Error's stack as Error.captureStackTrace(error, new.target)
  // does: frames through the newest new.target frame are left out, so a
  // subclass constructor never appears, and none remain if it is not running.
  if (newTarget && !startAfter) startAfter.set(newTarget);
  *handled = true; *limit = count < 0 ? 0 : uint32_t(count); return true;
}
// Whether a stack entry is a built-in function, which has no script.
bool IsBuiltinSite(JSContext* cx, JS::HandleObject frame) {
  auto* raw = js::CheckedUnwrapDynamic(frame, cx, false);
  return raw && raw->is<js::SavedFrame>() && IsBuiltinFrame(raw->as<js::SavedFrame>());
}
JSObject* Frame(JSContext* cx, JS::HandleValue receiver) {
  if (!receiver.isObject() || JS::GetClass(&receiver.toObject()) != &kSite ||
      !JS::GetReservedSlot(&receiver.toObject(), SiteFrame).isObject()) {
    Throw(cx, JSEXN_TYPEERR, nullptr, "CallSite method requires a captured CallSite");
    return nullptr;
  }
  return &JS::GetReservedSlot(&receiver.toObject(), SiteFrame).toObject();
}
// The caller-visible position, mapped through the frame's compilation origin.
bool Position(JSContext* cx, JS::HandleObject frame, v8::NativeSourcePosition* position) {
  JS::TaggedColumnNumberOneOrigin value;
  uint32_t line;
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  if (JS::GetSavedFrameLine(cx, principals, frame, &line, kVisible) != JS::SavedFrameResult::Ok ||
      JS::GetSavedFrameColumn(cx, principals, frame, &value, kVisible) != JS::SavedFrameResult::Ok) {
    JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm"); return false;
  }
  if (!value.isLimitedColumnNumber()) return Missing(cx, "Wasm CallSite metadata is not implemented");
  auto* raw = js::CheckedUnwrapDynamic(frame, cx, false);
  const auto* record = raw && raw->is<js::SavedFrame>()
      ? NativeFrameSourceRecord(raw->as<js::SavedFrame>()) : nullptr;
  *position = MapNativeSourcePosition(record, line, value.oneOriginValue());
  return true;
}
// The bridge's record of the function running in the first frame visible to
// this realm, the frame Position reports, or null when that is unknown.
v8::NativeSourceRecord* VisibleRecord(JSContext* cx, JS::HandleObject frame) {
  JS::RootedObject visible(cx, js::CheckedUnwrapDynamic(frame, cx, false));
  if (!visible || !visible->is<js::SavedFrame>()) return nullptr;
  const auto* security = JS_GetSecurityCallbacks(cx);
  if (security && security->subsumes) {
    auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
    visible = js::GetFirstSubsumedSavedFrame(cx, principals, visible, kVisible);
  } else {
    while (visible && visible->as<js::SavedFrame>().isSelfHosted(cx))
      visible = visible->as<js::SavedFrame>().getParent();
  }
  return visible ? NativeFrameSourceRecord(visible->as<js::SavedFrame>()) : nullptr;
}
// Where that function starts, or Nothing when that is unknown.
bool EnclosingPosition(JSContext* cx, JS::HandleObject frame,
                       mozilla::Maybe<v8::NativeSourcePosition>* result) {
  auto* record = VisibleRecord(cx, frame);
  if (!record) return true;
  if (!ReadNativeEnclosingPosition(cx, *record)) return false;
  *result = record->enclosingPosition;
  return true;
}
bool IsAwaitedFrame(JSContext* cx, JS::HandleObject frame, bool* result) {
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  JS::RootedString cause(cx);
  if (JS::GetSavedFrameAsyncCause(cx, principals, frame, &cause, kVisible) != JS::SavedFrameResult::Ok) {
    JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm");
    return false;
  }
  *result = false;
  return !cause || JS_StringEqualsLiteral(cx, cause, "await", result);
}

bool ReadPromiseCombinator(JSContext* cx, JS::HandleObject frame,
                          JS::SavedPromiseCombinator* combinator) {
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  if (JS::GetSavedFramePromiseCombinator(cx, principals, frame, combinator,
                                        kVisible) == JS::SavedFrameResult::Ok) {
    return true;
  }
  JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm");
  return false;
}

const char* PromiseCombinatorName(JS::SavedPromiseCombinatorKind kind) {
  using Kind = JS::SavedPromiseCombinatorKind;
  switch (kind) {
    case Kind::None: return nullptr;
    case Kind::All: return "all";
    case Kind::AllSettled: return "allSettled";
    case Kind::Any: return "any";
  }
  MOZ_CRASH("Invalid saved Promise combinator");
}

bool SiteIsPromiseAll(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  JS::SavedPromiseCombinator combinator;
  if (!frame || !ReadPromiseCombinator(cx, frame, &combinator)) return false;
  args.rval().setBoolean(combinator.kind == JS::SavedPromiseCombinatorKind::All);
  return true;
}

bool SitePromiseIndex(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  JS::SavedPromiseCombinator combinator;
  if (!frame || !ReadPromiseCombinator(cx, frame, &combinator)) return false;
  if (combinator.kind == JS::SavedPromiseCombinatorKind::None)
    args.rval().setNull();
  else
    args.rval().setNumber(combinator.index);
  return true;
}

bool SiteIsAsync(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  bool awaited;
  if (!frame || !IsAwaitedFrame(cx, frame, &awaited)) return false;
  args.rval().setBoolean(awaited);
  return true;
}
bool MatchesCall(js::NativeObject& object, js::PropertyInfo property,
                 JSObject* callee) {
  if (property.isDataProperty()) {
    const JS::Value value = object.getSlot(property.slot());
    return value.isObject() && &value.toObject() == callee;
  }
  return property.isAccessorProperty() &&
         (object.getGetter(property) == callee ||
          object.getSetter(property) == callee);
}

// Only inspect native slots. Looking up an alias must never invoke a getter,
// a resolve hook, a property interceptor, or a proxy trap.
bool MethodName(JSContext* cx, JS::HandleObject receiver,
                JS::HandleObject identity, JS::HandleObject callee,
                JS::MutableHandleString result) {
  result.set(nullptr);
  if (!callee || !callee->is<JSFunction>()) return true;
  JS::RootedFunction fun(cx, &callee->as<JSFunction>());
  JS::RootedString name(cx);
  {
    JSAutoRealm functionRealm(cx, fun);
    if (!JS_GetFunctionId(cx, fun, &name)) return false;
    if (name && name->length()) {
      if ((fun->isGetter() || fun->isSetter()) && name->length() >= 4) {
        JS::RootedString prefix(cx, JS_NewDependentString(cx, name, 0, 4));
        bool getter, setter;
        if (!prefix || !JS_StringEqualsLiteral(cx, prefix, "get ", &getter) ||
            !JS_StringEqualsLiteral(cx, prefix, "set ", &setter)) return false;
        if (getter || setter) {
          name = JS_NewDependentString(cx, name, 4, name->length() - 4);
          if (!name) return false;
        }
      }
    } else {
      if (!JS_GetFunctionDisplayId(cx, fun, &name)) return false;
      for (size_t end = name ? name->length() : 0; end; --end) {
        char16_t ch;
        if (!JS_GetStringCharAt(cx, name, end - 1, &ch)) return false;
        if (ch == '.') {
          name = JS_NewDependentString(cx, name, end, name->length() - end);
          if (!name) return false;
          break;
        }
      }
    }
  }
  if (name && name->length()) {
    JS::RootedValue wrapped(cx, JS::StringValue(name));
    if (!JS_WrapValue(cx, &wrapped)) return false;
    name = wrapped.toString();
    JS::RootedId key(cx);
    if (!JS_StringToId(cx, name, &key)) return false;
    for (JSObject* obj = receiver; obj && obj->is<js::NativeObject>();
         obj = obj->staticPrototype()) {
      auto& native = obj->as<js::NativeObject>();
      if (auto property = native.lookupPure(key)) {
        if (MatchesCall(native, *property, identity)) {
          result.set(name);
          return true;
        }
        break;
      }
    }
  }

  JS::PropertyKey found = JS::PropertyKey::Void();
  JS::AutoCheckCannotGC nogc;
  for (JSObject* obj = receiver; obj && obj->is<js::NativeObject>();
       obj = obj->staticPrototype()) {
    auto& native = obj->as<js::NativeObject>();
    for (js::ShapePropertyIter<js::NoGC> it(native.shape()); !it.done(); it++) {
      auto property = *it;
      auto key = property.key();
      if (!property.enumerable() || !key.isString() ||
          !MatchesCall(native, property, identity))
        continue;
      if (!found.isVoid() && found != key) return true;
      found = key;
    }
  }
  if (found.isString()) result.set(found.toString());
  return true;
}

struct CallNames {
  explicit CallNames(JSContext* cx) : type(cx), method(cx) {}
  JS::RootedString type;
  JS::RootedString method;
  bool constructing = false;
};

bool ReadCallNames(JSContext* cx, JS::HandleObject site, CallNames& names,
                   bool needType, bool needMethod) {
  JS::RootedValue receiver(cx, JS::GetReservedSlot(site, SiteReceiver));
  JS::RootedObject callee(cx, JS::GetReservedSlot(site, SiteCallee).toObjectOrNull());
  names.constructing = JS::GetReservedSlot(site, SiteConstructing).toBoolean();
  if (!callee || receiver.isNullOrUndefined()) return true;
  JS::RootedObject object(cx, JS::ToObject(cx, receiver));
  if (!object) return false;
  if (js::IsWrapper(object)) {
    object = js::CheckedUnwrapDynamic(object, cx);
    if (!object) return !JS_IsExceptionPending(cx);
  }
  if (js::IsWrapper(callee)) {
    callee = js::CheckedUnwrapDynamic(callee, cx);
    if (!callee) return !JS_IsExceptionPending(cx);
  }
  {
    JSAutoRealm realm(cx, object);
    if (needType && !names.constructing && !JS_IsGlobalObject(object) &&
        !js::IsWindowProxy(object)) {
      if (js::IsProxy(object)) {
        names.type = JS_NewStringCopyZ(cx, "Proxy");
      } else {
        if (object->is<JSFunction>()) {
          JS::RootedFunction fun(cx, &object->as<JSFunction>());
          if (!JS_GetFunctionDisplayId(cx, fun, &names.type)) return false;
        }
        if (!names.type || !names.type->length())
          names.type =
              v8::constructor_names::GetNativeConstructorName(cx, object);
      }
      if (!names.type) return false;
    }
    if (needMethod && !js::IsProxy(object)) {
      // Property slots in the receiver's realm can hold a wrapper for the
      // original function. Compare that identity when walking its properties.
      JS::RootedObject localCallee(cx, callee);
      if (!JS_WrapObject(cx, &localCallee)) return false;
      if (!MethodName(cx, object, localCallee, callee, &names.method))
        return false;
    }
  }
  for (auto* name : {&names.type, &names.method}) {
    if (name->get()) {
      JS::RootedValue wrapped(cx, JS::StringValue(name->get()));
      if (!JS_WrapValue(cx, &wrapped)) return false;
      name->set(wrapped.toString());
    }
  }
  return true;
}

bool EndsWithMethod(JSContext* cx, JS::HandleString name,
                    JS::HandleString method, bool* matches) {
  *matches = false;
  if (method->length() > name->length()) return true;
  size_t start = name->length() - method->length();
  if (start) {
    char16_t before;
    if (!JS_GetStringCharAt(cx, name, start - 1, &before)) return false;
    if (before != '.' && before != ' ') return true;
  }
  JS::RootedString suffix(
      cx, JS_NewDependentString(cx, name, start, method->length()));
  return suffix && js::EqualStrings(cx, suffix, method, matches);
}

bool AppendCallName(JSContext* cx, js::JSStringBuilder& text,
                    JS::HandleString name, CallNames& names) {
  if (names.constructing && !text.append("new ")) return false;
  if (!name || !name->length()) {
    if (names.type && (!text.append(names.type) || !text.append('.')))
      return false;
    return names.method ? text.append(names.method)
                        : text.append("<anonymous>");
  }
  if (names.type) {
    bool identifier, same;
    if (!JS_IsIdentifier(cx, name, &identifier) ||
        !js::EqualStrings(cx, name, names.type, &same))
      return false;
    if (identifier && !same && (!text.append(names.type) || !text.append('.')))
      return false;
  }
  if (!text.append(name)) return false;
  if (names.type && names.method) {
    bool matches;
    if (!EndsWithMethod(cx, name, names.method, &matches)) return false;
    if (!matches && (!text.append(" [as ") || !text.append(names.method) ||
                     !text.append(']')))
      return false;
  }
  return true;
}

bool SiteCallName(JSContext* cx, const JS::CallArgs& args, bool type) {
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  CallNames names(cx);
  if (!frame) return false;
  JS::RootedObject site(cx, &args.thisv().toObject());
  if (!ReadCallNames(cx, site, names, type, !type)) return false;
  JSString* value = type ? names.type.get() : names.method.get();
  if (value)
    args.rval().setString(value);
  else
    args.rval().setNull();
  return true;
}
bool SiteTypeName(JSContext* cx, unsigned argc, JS::Value* vp) {
  return SiteCallName(cx, JS::CallArgsFromVp(argc, vp), true);
}
bool SiteMethodName(JSContext* cx, unsigned argc, JS::Value* vp) {
  return SiteCallName(cx, JS::CallArgsFromVp(argc, vp), false);
}

// The name of the built-in function of a stack entry, in this realm. A bound
// or wrapped function never gets here: the engine reports the real one.
bool BuiltinName(JSContext* cx, JS::HandleObject site, JS::MutableHandleString name) {
  name.set(nullptr);
  JS::RootedObject callee(cx, JS::GetReservedSlot(site, SiteCallee).toObjectOrNull());
  callee = callee ? js::CheckedUnwrapDynamic(callee, cx) : nullptr;
  if (!callee || !callee->is<JSFunction>()) return !JS_IsExceptionPending(cx);
  {
    JSAutoRealm realm(cx, callee);
    JS::RootedFunction function(cx, &callee->as<JSFunction>());
    if (!JS_GetFunctionId(cx, function, name)) return false;
  }
  JS::RootedValue value(cx);
  if (!name) return true;
  value.setString(name);
  if (!JS_WrapValue(cx, &value)) return false;
  name.set(value.toString());
  return true;
}
// "Array.map (<anonymous>)" or "new Promise (<anonymous>)".
JSString* FormatBuiltinSite(JSContext* cx, JS::HandleObject site) {
  JS::RootedString name(cx);
  CallNames names(cx);
  if (!BuiltinName(cx, site, &name) || !ReadCallNames(cx, site, names, true, true)) return nullptr;
  js::JSStringBuilder text(cx);
  const bool named = (name && name->length()) || names.type || names.constructing;
  if ((named && (!AppendCallName(cx, text, name, names) || !text.append(" ("))) ||
      !text.append("<anonymous>") || (named && !text.append(')'))) return nullptr;
  return text.finishString();
}

JSString* FormatSite(JSContext* cx, JS::HandleObject frame, JS::HandleObject site) {
  if (IsBuiltinSite(cx, frame)) return FormatBuiltinSite(cx, site);
  JS::SavedPromiseCombinator combinator;
  if (!ReadPromiseCombinator(cx, frame, &combinator)) return nullptr;
  if (const char* name = PromiseCombinatorName(combinator.kind)) {
    js::JSStringBuilder text(cx);
    if (!text.append("async Promise.") || !text.append(name, std::strlen(name)) ||
        !text.append(" (index ") ||
        !js::NumberValueToStringBuilder(JS::NumberValue(combinator.index), text) ||
        !text.append(')')) {
      return nullptr;
    }
    return text.finishString();
  }
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  JS::RootedString name(cx), file(cx);
  v8::NativeSourcePosition position;
  if (!Position(cx, frame, &position)) return nullptr;
  const int32_t line = NativeSourceApiCoordinate(position.line);
  const int32_t column = NativeSourceApiCoordinate(position.column);
  if (JS::GetSavedFrameSource(cx, principals, frame, &file, kVisible) != JS::SavedFrameResult::Ok ||
      JS::GetSavedFrameFunctionDisplayName(cx, principals, frame, &name, kVisible) != JS::SavedFrameResult::Ok) {
    JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm"); return nullptr;
  }
  const auto* record = VisibleRecord(cx, frame);
  if (!ReadNativeFunctionName(cx, record, &name)) return nullptr;
  js::JSStringBuilder text(cx);
  bool awaited;
  if (!IsAwaitedFrame(cx, frame, &awaited)) return nullptr;
  CallNames names(cx);
  if (!ReadCallNames(cx, site, names, true, true)) return nullptr;
  // Eval code has no file, so V8 says what compiled it, unless a sourceURL
  // comment names it.
  const bool unnamedEval = record && record->evalOrigin && !record->source->hasDisplayURL();
  bool named = (name && name->length()) || names.type || names.constructing;
  if ((awaited && !text.append("async ")) ||
      (named && (!AppendCallName(cx, text, name, names) || !text.append(" ("))) ||
      (unnamedEval && (!text.append(record->evalOrigin->data(), record->evalOrigin->size()) ||
                       !text.append(", "))) ||
      // V8's AppendFileLocation names code from no file, such as a function
      // compiled without a filename, <anonymous>.
      !(!unnamedEval && file->length() ? text.append(file) : text.append("<anonymous>")) ||
      // V8 leaves out a zero line, and a zero column after it.
      (line && (!text.append(':') || !js::NumberValueToStringBuilder(JS::Int32Value(line), text) ||
                (column && (!text.append(':') ||
                    !js::NumberValueToStringBuilder(JS::Int32Value(column), text))))) ||
      (named && !text.append(')'))) return nullptr;
  return text.finishString();
}
bool SiteText(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  if (!frame) return false;
  JS::RootedObject site(cx, &args.thisv().toObject());
  JS::RootedString text(cx, FormatSite(cx, frame, site));
  if (!text) return false;
  args.rval().setString(text); return true;
}
enum SiteField { Filename, ScriptName, FunctionName, Line, Column, EnclosingLine, EnclosingColumn };
bool SiteFieldCall(JSContext* cx, unsigned argc, JS::Value* vp, SiteField field) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  if (!frame) return false;
  JS::SavedPromiseCombinator combinator;
  if (!ReadPromiseCombinator(cx, frame, &combinator)) return false;
  if (const char* name = PromiseCombinatorName(combinator.kind)) {
    if (field == FunctionName) {
      JSString* text = JS_NewStringCopyZ(cx, name);
      if (!text) return false;
      args.rval().setString(text);
    } else {
      args.rval().setNull();
    }
    return true;
  }
  if (IsBuiltinSite(cx, frame)) {
    // Only its name is known; V8 has no file and no position either.
    JS::RootedObject site(cx, &args.thisv().toObject());
    JS::RootedString name(cx);
    if (field == FunctionName && !BuiltinName(cx, site, &name)) return false;
    if (name) args.rval().setString(name); else args.rval().setNull();
    return true;
  }
  const auto* record = VisibleRecord(cx, frame);
  const bool eval = record && record->evalOrigin;
  if (eval && (field == Filename || (field == ScriptName && !record->source->hasDisplayURL()))) {
    // Eval code has no file. The engine names it after what compiled it.
    args.rval().setUndefined();
    return true;
  }
  if (field == Filename) {
    // SavedFrame.source prefers sourceURL. Keep the actual original filename
    // separately rather than silently aliasing two distinct native fields.
    JS::Value value = JS::GetReservedSlot(&args.thisv().toObject(), SiteOriginalFilename);
    if (value.isUndefined()) return Missing(cx, "Original filename of this saved frame is unavailable");
    args.rval().set(value); return true;
  }
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  if (field == EnclosingLine || field == EnclosingColumn) {
    mozilla::Maybe<v8::NativeSourcePosition> position;
    if (!EnclosingPosition(cx, frame, &position)) return false;
    // V8 reports an unknown position, or one below 1, as null.
    const int32_t value = position
        ? NativeSourceApiCoordinate(field == EnclosingLine ? position->line : position->column) : 0;
    if (value > 0) args.rval().setInt32(value); else args.rval().setNull();
    return true;
  }
  if (field == Line || field == Column) {
    v8::NativeSourcePosition position;
    if (!Position(cx, frame, &position)) return false;
    // V8 reports a position below 1 as null.
    const int32_t value = NativeSourceApiCoordinate(field == Line ? position.line : position.column);
    if (value > 0) args.rval().setInt32(value); else args.rval().setNull();
    return true;
  }
  JS::RootedString text(cx);
  auto result = field == ScriptName
      ? JS::GetSavedFrameSource(cx, principals, frame, &text, kVisible)
      : JS::GetSavedFrameFunctionDisplayName(cx, principals, frame, &text, kVisible);
  if (result != JS::SavedFrameResult::Ok) {
    JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm"); return false;
  }
  if (field == FunctionName && !ReadNativeFunctionName(cx, record, &text)) return false;
  if (text) args.rval().setString(text); else args.rval().setNull();
  return true;
}
bool SiteFilename(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFieldCall(cx, argc, vp, Filename); }
bool SiteScriptName(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFieldCall(cx, argc, vp, ScriptName); }
bool SiteFunctionName(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFieldCall(cx, argc, vp, FunctionName); }
bool SiteLine(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFieldCall(cx, argc, vp, Line); }
bool SiteColumn(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFieldCall(cx, argc, vp, Column); }
bool SiteEnclosingLine(JSContext* cx, unsigned argc, JS::Value* vp) {
  return SiteFieldCall(cx, argc, vp, EnclosingLine);
}
bool SiteEnclosingColumn(JSContext* cx, unsigned argc, JS::Value* vp) {
  return SiteFieldCall(cx, argc, vp, EnclosingColumn);
}
bool SiteIsConstructor(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  if (!Frame(cx, args.thisv())) return false;
  args.rval().set(JS::GetReservedSlot(&args.thisv().toObject(), SiteConstructing));
  return true;
}
// Whether V8 calls the frame's code without an object: V8 names no type for it.
bool ReceiverIsToplevel(JSContext* cx, JS::HandleValue receiver) {
  if (receiver.isNullOrUndefined()) return true;
  if (!receiver.isObject()) return false;
  JSObject* object = js::CheckedUnwrapDynamic(&receiver.toObject(), cx, false);
  return object && (JS_IsGlobalObject(object) || js::IsWindowProxy(object));
}
enum class SiteFact { ThisValue, Function, EvalOrigin, IsToplevel, IsEval, IsNative };
bool SiteFactCall(JSContext* cx, unsigned argc, JS::Value* vp, SiteFact fact) {
  auto args = JS::CallArgsFromVp(argc, vp);
  JS::RootedObject frame(cx, Frame(cx, args.thisv()));
  if (!frame) return false;
  JSObject* site = &args.thisv().toObject();
  JS::RootedValue receiver(cx, JS::GetReservedSlot(site, SiteReceiver));
  JS::RootedValue callee(cx, JS::GetReservedSlot(site, SiteCallee));
  const bool constructing = JS::GetReservedSlot(site, SiteConstructing).toBoolean();
  const auto* record = VisibleRecord(cx, frame);
  args.rval().setUndefined();
  switch (fact) {
    case SiteFact::ThisValue:
      // Strict code keeps its receiver private, and so does a frame that
      // cannot tell. Sloppy code always runs on an object.
      if (!record || record->strict || (constructing && receiver.isNullOrUndefined())) return true;
      if (receiver.isNullOrUndefined()) {
        JS::RootedObject global(cx, JS::CurrentGlobalOrNull(cx));
        args.rval().setObject(*js::ToWindowProxyIfWindow(global));
        return true;
      }
      if (JSObject* object = JS::ToObject(cx, receiver)) {
        args.rval().setObject(*object);
        return true;
      }
      return false;
    case SiteFact::Function:
      if (record && !record->strict && std::get<2>(record->key) && callee.isObject()) args.rval().set(callee);
      return true;
    case SiteFact::EvalOrigin:
      if (record && record->evalOrigin) {
        JSString* text = JS_NewUCStringCopyN(cx, record->evalOrigin->data(), record->evalOrigin->size());
        if (!text) return false;
        args.rval().setString(text);
      }
      return true;
    case SiteFact::IsToplevel:
      args.rval().setBoolean(!constructing && ReceiverIsToplevel(cx, receiver));
      return true;
    case SiteFact::IsEval:
      args.rval().setBoolean(record && record->evalOrigin);
      return true;
    case SiteFact::IsNative:
      // V8 means code of its own JavaScript extensions, which it no longer has.
      args.rval().setBoolean(false);
      return true;
  }
  MOZ_CRASH("unknown CallSite fact");
}
bool SiteThis(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::ThisValue); }
bool SiteFunction(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::Function); }
bool SiteEvalOrigin(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::EvalOrigin); }
bool SiteIsToplevel(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::IsToplevel); }
bool SiteIsEval(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::IsEval); }
bool SiteIsNative(JSContext* cx, unsigned argc, JS::Value* vp) { return SiteFactCall(cx, argc, vp, SiteFact::IsNative); }

JSObject* Trace(JSContext* cx, JS::HandleObject state, JS::HandleObject capture) {
  JS::RootedObject array(cx, JS::NewArrayObject(cx, 0));
  if (!array) return nullptr;
  JS::RootedObject frame(cx, JS::GetReservedSlot(capture, SavedStack).toObjectOrNull());
  JS::RootedObject prototype(cx, &JS::GetReservedSlot(state, SitePrototype).toObject());
  JS::RootedObject files(cx, &JS::GetReservedSlot(capture, SourceFiles).toObject());
  JS::RootedObject records(cx, JS::GetReservedSlot(capture, CallRecords).toObjectOrNull());
  uint32_t count = 0;
  int32_t limit = JS::GetReservedSlot(capture, CaptureLimit).toInt32();
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  while (frame && count < uint32_t(limit)) {
    JS::RootedObject site(cx, JS_NewObjectWithGivenProto(cx, &kSite, prototype));
    if (!site) return nullptr;
    JS::SetReservedSlot(site, SiteFrame, JS::ObjectValue(*frame));
    JS::RootedValue receiver(cx);
    JS::RootedObject callee(cx);
    bool constructing;
    if (!JS::GetSavedFrameCall(cx, principals, frame, records, &receiver, &callee,
                               &constructing, kVisible)) return nullptr;
    JS::SetReservedSlot(site, SiteReceiver, receiver);
    JS::SetReservedSlot(site, SiteCallee, JS::ObjectOrNullValue(callee));
    JS::SetReservedSlot(site, SiteConstructing, JS::BooleanValue(constructing));
    uint32_t sourceId;
    if (JS::GetSavedFrameSourceId(cx, principals, frame, &sourceId, kVisible) != JS::SavedFrameResult::Ok) {
      JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm"); return nullptr;
    }
    JS::RootedValue filename(cx);
    if (IsBuiltinSite(cx, frame)) filename.setNull();
    else if (!JS_GetElement(cx, files, sourceId, &filename)) return nullptr;
    if (filename.isUndefined()) {
      // A suspended caller's script need not be on the live stack. Its
      // SavedFrame retains the source captured at the suspension point.
      auto* raw = js::CheckedUnwrapDynamic(frame, cx, false);
      auto* source = raw && raw->is<js::SavedFrame>() ? NativeFrameSource(raw->as<js::SavedFrame>()) : nullptr;
      if (source) {
        const char* original = source->filename();
        if (original) {
          JS::RootedString text(cx, JS_NewStringCopyUTF8Z(cx, JS::ConstUTF8CharsZ(original, std::strlen(original))));
          if (!text) return nullptr;
          filename.setString(text);
        } else {
          filename.setNull();
        }
      }
    }
    JS::SetReservedSlot(site, SiteOriginalFilename, filename);
    if (!JS_SetElement(cx, array, count++, site)) return nullptr;
    JS::RootedObject parent(cx);
    if (JS::GetSavedFrameParent(cx, principals, frame, &parent, kVisible) != JS::SavedFrameResult::Ok) {
      JS_ReportErrorASCII(cx, "Captured frame is not visible in this realm"); return nullptr;
    }
    if (!parent) {
      JS::RootedObject asyncParent(cx);
      if (JS::GetSavedFrameAsyncParent(cx, principals, frame, &asyncParent, kVisible) != JS::SavedFrameResult::Ok)
        return nullptr;
      if (asyncParent) {
        if (!JS_WrapObject(cx, &asyncParent)) return nullptr;
        bool awaited;
        if (!IsAwaitedFrame(cx, asyncParent, &awaited)) return nullptr;
        if (awaited) parent = asyncParent;
      }
    }
    if (parent && !JS_WrapObject(cx, &parent)) return nullptr;
    frame = parent;
  }
  return array;
}
bool DefaultPrepare(JSContext* cx, JS::HandleObject state, JS::HandleValue error,
                    JS::HandleObject trace, JS::MutableHandleValue out) {
  JS::RootedValue toString(cx, JS::GetReservedSlot(state, OriginalToString));
  JS::RootedValue header(cx);
  if (!JS::Call(cx, error, toString, JS::HandleValueArray::empty(), &header)) return false;
  js::JSStringBuilder text(cx);
  if (!text.append(header.toString())) return false;
  uint32_t count;
  if (!JS::GetArrayLength(cx, trace, &count)) return false;
  for (uint32_t i = 0; i < count; i++) {
    JS::RootedValue site(cx);
    if (!JS_GetElement(cx, trace, i, &site)) return false;
    JS::RootedObject frame(cx, Frame(cx, site));
    if (!frame) return false;
    JS::RootedObject entry(cx, &site.toObject());
    JS::RootedString formatted(cx, FormatSite(cx, frame, entry));
    if (!formatted || !text.append("\n    at ") || !text.append(formatted)) return false;
  }
  JS::RootedString result(cx, text.finishString());
  if (!result) return false;
  out.setString(result); return true;
}
// A borrowed accessor follows the target's actual creation realm/cache. It
// never invokes traps on an ordinary Proxy or invents a capture for a target.
JSObject* Target(JSContext* cx, JS::HandleValue value) {
  if (!value.isObject()) return nullptr;
  JSObject* object = &value.toObject();
  if (js::IsWrapper(object)) {
    object = js::CheckedUnwrapStatic(object);
    if (!object) JS_ReportErrorASCII(cx, "Error stack target access denied");
    return object;
  }
  return js::IsProxy(object) ? nullptr : object;
}
bool AccessStack(JSContext* cx, const JS::CallArgs& args, bool set) {
  JS::RootedObject target(cx, Target(cx, args.thisv()));
  args.rval().setUndefined();
  if (!target) return !JS_IsExceptionPending(cx);
  JS::RootedValue result(cx);
  {
    JSAutoRealm realm(cx, target);
    JS::RootedObject state(cx, State(cx));
    if (!state) return !JS_IsExceptionPending(cx);
    JS::RootedObject map(cx, &JS::GetReservedSlot(state, Cache).toObject());
    JS::RootedValue key(cx, JS::ObjectValue(*target)), stored(cx);
    if (!JS::GetWeakMapEntry(cx, map, key, &stored)) return false;
    if (!stored.isObject()) return true;
    JS::RootedObject capture(cx, &stored.toObject());
    if (set) {
      result = args.get(0);
      if (!JS_WrapValue(cx, &result)) return false;
      JS::SetReservedSlot(capture, PreparedValue, result);
      JS::SetReservedSlot(capture, CallRecords, JS::NullValue());
      JS::SetReservedSlot(capture, Cached, JS::BooleanValue(true)); return true;
    }
    if (JS::GetReservedSlot(capture, Cached).toBoolean()) {
      result = JS::GetReservedSlot(capture, PreparedValue);
    } else {
      JS::RootedObject trace(cx, Trace(cx, state, capture));
      if (!trace) return false;
      auto owner=v8::ReadNativeEngineState(cx);MOZ_RELEASE_ASSERT(owner);
      bool& preparing=owner->nativeStackPreparing;
      if (preparing) {
        if (!DefaultPrepare(cx, state, key, trace, &result)) return false;
      } else {
        preparing = true;
        auto clear = mozilla::MakeScopeExit([&] { preparing = false; });
        bool handled=false;
        if(!v8::bridge::NativeExceptionServices::PrepareNativeStack(cx,key,trace,&handled,&result))return false;
        if(!handled){
        JS::RootedValue callback(cx, JS::GetReservedSlot(state, PrepareCallback));
        if (callback.isObject()) {
          JS::RootedValueArray<3> values(cx);
          values[0].setObject(*js::ToWindowProxyIfWindow(JS::CurrentGlobalOrNull(cx)));
          values[1].set(key); values[2].setObject(*trace);
          if (!JS::Call(cx, JS::UndefinedHandleValue, callback, values, &result)) return false;
        } else {
          JS::RootedObject error(cx, &JS::GetReservedSlot(state, OriginalError).toObject());
          if (!JS_GetProperty(cx, error, "prepareStackTrace", &callback)) return false;
          if (callback.isObject() && JS::IsCallable(&callback.toObject())) {
            JS::RootedValueArray<2> values(cx); values[0].set(key); values[1].setObject(*trace);
            JS::RootedValue receiver(cx, JS::ObjectValue(*error));
            if (!JS::Call(cx, receiver, callback, values, &result)) return false;
          } else if (!DefaultPrepare(cx, state, key, trace, &result)) return false;
        }
        }
      }
      JS::SetReservedSlot(capture, PreparedValue, result);
      JS::SetReservedSlot(capture, CallRecords, JS::NullValue());
      JS::SetReservedSlot(capture, Cached, JS::BooleanValue(true));
    }
  }
  if (!JS_WrapValue(cx, &result)) return false;
  args.rval().set(result); return true;
}
bool GetStack(JSContext* cx, unsigned argc, JS::Value* vp) { return AccessStack(cx, JS::CallArgsFromVp(argc, vp), false); }
bool SetStack(JSContext* cx, unsigned argc, JS::Value* vp) { return AccessStack(cx, JS::CallArgsFromVp(argc, vp), true); }
JSObject* CaptureSourceFiles(JSContext* cx) {
  JS::RootedObject nullPrototype(cx);
  JS::RootedObject files(cx, JS_NewObjectWithGivenProto(cx, nullptr, nullPrototype));
  if (!files) return nullptr;
  auto* principals = JS::GetRealmPrincipals(JS::GetCurrentRealmOrNull(cx));
  for (js::NonBuiltinFrameIter iter(cx, principals); !iter.done(); ++iter) {
    if (!iter.hasScript()) continue;
    JS::RootedScript script(cx, iter.script());
    uint32_t id = script->scriptSource()->id();
    JS::RootedValue value(cx, JS::NullValue());
    if (const char* filename = script->filename()) {
      JS::RootedString name(cx, JS_NewStringCopyUTF8Z(cx, JS::ConstUTF8CharsZ(filename, std::strlen(filename))));
      if (!name) return nullptr;
      value.setString(name);
    }
    if (!JS_DefineElement(cx, files, id, value, 0)) return nullptr;
  }
  return files;
}
// Set while ThrowReplacementError creates its error, so the hook does not
// reword that error again.
thread_local bool creatingReplacement = false;

// Replaces an error the engine is still constructing with one that says
// |message|, keeping its location, error number and captured stack. The
// engine's own report carries the new text too, so every reader sees it:
// the message property, the stack and v8::Message::Get. Returning with the
// replacement pending lets the engine finish its report (for example,
// OverRecursed status) before any JS catch observes the error.
bool ThrowReplacementError(JSContext* cx, JS::Handle<js::ErrorObject*> error,
                           JS::HandleObject stack, const JSErrorReport& original,
                           JSExnType type, const char* message) {
  JSErrorReport report;
  report.initBorrowedMessage(message);
  report.filename = original.filename;
  report.sourceId = original.sourceId;
  report.lineno = original.lineno;
  report.column = original.column;
  report.errorNumber = original.errorNumber;
  report.errorMessageName = original.errorMessageName;
  report.exnType = type;
  report.isMuted = original.isMuted;
  if (original.linebuf()) {
    report.initBorrowedLinebuf(original.linebuf(), original.linebufLength(),
                               original.tokenOffset());
  }

  JS::RootedString text(cx, JS_NewStringCopyUTF8Z(cx, JS::ConstUTF8CharsZ(message, strlen(message))));
  if (!text) return false;
  JS::RootedString file(cx, error->fileName(cx));
  auto owned = js::CopyErrorReport(cx, &report);
  if (!owned) return false;
  if (original.notes) {
    owned->notes = original.notes->copy(cx);
    if (!owned->notes) return false;
  }
  creatingReplacement = true;
  auto reset = mozilla::MakeScopeExit([] { creatingReplacement = false; });
  JS::Rooted<js::ErrorObject*> replacement(cx, js::ErrorObject::create(
      cx, type, stack, file, error->sourceId(), error->lineNumber(),
      error->columnNumber(), std::move(owned), text, JS::NothingHandleValue));
  if (!replacement) return false;
  JS::RootedValue value(cx, JS::ObjectValue(*replacement));
  JS::SetPendingExceptionStack(cx, JS::ExceptionStack(cx, value, stack));
  return false;
}

// Substitutes the numbered fields of a Node diagnostic: {0} is the first
// argument.
std::string FormatDiagnostic(const diagnostics::Format& format,
                             std::initializer_list<const std::string*> arguments) {
  std::string out;
  for (const char* c = format.message; *c; ++c) {
    if (c[0] == '{' && c[1] >= '0' && c[1] <= '9' && c[2] == '}') {
      const size_t index = size_t(c[1] - '0');
      MOZ_RELEASE_ASSERT(index < arguments.size());
      out += *arguments.begin()[index];
      c += 2;
      continue;
    }
    out += *c;
  }
  return out;
}

bool IsClassConstructor(JSContext* cx, JSObject* callee, JSProtoKey key) {
  JS::RootedObject constructor(cx);
  return JS_GetClassObject(cx, key, &constructor) && constructor == callee;
}

// V8's wording for an error the engine words differently, when it depends on
// what the error is about, which only the engine knows (spidermonkey-core
// patch 0052 records it while it reports the error). Node code and tests
// observe these messages. Leaves |out| empty when V8 words the error as the
// engine does or nothing was recorded.
bool NodeOriginMessage(JSContext* cx, const js::ErrorObject& error,
                       const JSErrorReport& report, std::string& out) {
  JS::RootedObject callee(cx), holder(cx);
  const char* parameter = nullptr;
  JS::RootedId id(cx);
  if (!JS::GetReportingErrorOrigin(cx, &callee, &parameter, &holder, &id)) return true;
  try {
    // "Cannot set property origin of [object URL] which has only a getter"
    // names the accessor's holder, here URL.prototype.
    // "Cannot delete property 'exitCode' of #<process>" names the object
    // that refused the delete.
    if (holder && (report.errorNumber == JSMSG_GETTER_ONLY ||
                   report.errorNumber == JSMSG_CANT_DELETE)) {
      std::string key, owner;
      if (!v8::NodePropertyKeyDiagnostic(cx, id, key) ||
          !v8::NodeObjectDiagnostic(cx, holder, owner)) {
        return false;
      }
      out = FormatDiagnostic(report.errorNumber == JSMSG_GETTER_ONLY
                                 ? diagnostics::kGetterOnly
                                 : diagnostics::kCantDelete,
                             {&key, &owner});
      return true;
    }
    // "Cannot assign to read only property '0' of object '[object Array]'"
    // names the receiver of the refused strict-mode assignment.
    if (holder && report.errorNumber == JSMSG_READ_ONLY) {
      std::string key, owner;
      std::string type = JS::IsCallable(holder) ? "function" : "object";
      if (!v8::NodePropertyKeyDiagnostic(cx, id, key) ||
          !v8::NodeObjectDiagnostic(cx, holder, owner)) {
        return false;
      }
      out = FormatDiagnostic(diagnostics::kStrictReadOnlyProperty,
                             {&key, &type, &owner});
      return true;
    }
    // "Cannot add property 2, object is not extensible" names the index, which
    // the engine's text for an array of fixed length, a frozen one among them,
    // leaves out.
    if (holder && report.errorNumber == JSMSG_CANT_DEFINE_PAST_ARRAY_LENGTH) {
      std::string key;
      if (!v8::NodePropertyKeyDiagnostic(cx, id, key)) return false;
      out = FormatDiagnostic({diagnostics::kAddPropertyNonExtensible, 1, diagnostics::ErrorKind::Type}, {&key});
      return true;
    }
    // "Invalid flags supplied to RegExp constructor 'gg'" names all the flags,
    // the engine's text only the first one refused.
    if (report.errorNumber == JSMSG_BAD_REGEXP_FLAG && parameter &&
        std::strcmp(parameter, "flags") == 0) {
      std::string flags;
      if (!v8::NodePropertyKeyDiagnostic(cx, id, flags)) return false;
      out = FormatDiagnostic(diagnostics::kInvalidRegExpFlags, {&flags});
      return true;
    }
    // "Class constructor Server cannot be invoked without 'new'".
    if (callee && report.errorNumber == JSMSG_CANT_CALL_CLASS_CONSTRUCTOR) {
      // The name in the source, or the one from an assignment or a property;
      // JS_GetFunctionId gives only the first.
      JS::RootedString name(cx, callee->as<JSFunction>().fullExplicitOrInferredName());
      std::string text;
      if (name && JS_GetStringLength(name)) {
        JS::UniqueChars utf8 = JS_EncodeStringToUTF8(cx, name);
        if (!utf8) return false;
        text = utf8.get();
      }
      out = text.empty() ? diagnostics::kAnonymousClassConstructorCall
                         : FormatDiagnostic(diagnostics::kClassConstructorCall, {&text});
      return true;
    }
    // V8 words every rejected ArrayBuffer and SharedArrayBuffer length the
    // same way, by parameter.
    if (callee && parameter && error.type() == JSEXN_RANGEERR &&
        (IsClassConstructor(cx, callee, JSProto_ArrayBuffer) ||
         IsClassConstructor(cx, callee, JSProto_SharedArrayBuffer))) {
      out = std::strcmp(parameter, "maxByteLength") == 0
                ? diagnostics::kInvalidArrayBufferMaxLength.message
                : diagnostics::kInvalidArrayBufferLength.message;
    }
  } catch (const std::bad_alloc&) {
    JS_ReportOutOfMemory(cx);
    return false;
  }
  return !JS_IsExceptionPending(cx);
}

// SpiderMonkey reports a strict assignment to an undeclared name as
// "assignment to undeclared variable <name>"; V8, whose text Node's code
// and tests observe, says "<name> is not defined". Rewrite the new error's
// message while it is being created, before any code sees it.
bool NormalizeUndefinedBindingMessage(JSContext* cx, JS::HandleObject target,
                                      JS::HandleObject captureMap) {
  if (!target->is<js::ErrorObject>()) return true;
  auto& error = target->as<js::ErrorObject>();
  if (error.type() != JSEXN_REFERENCEERR) return true;
  const auto* report = error.getErrorReport();
  if (!report || report->errorNumber != JSMSG_UNDECLARED_VAR) return true;

  // A stack recapture on an existing error must preserve the user's message.
  JS::RootedValue key(cx, JS::ObjectValue(*target));
  JS::RootedValue existing(cx);
  if (!JS::GetWeakMapEntry(cx, captureMap, key, &existing)) return false;
  if (!existing.isUndefined()) return true;

  // The strict assignment recorded the actual identifier in its operand.
  // Node's unchanged module job adds any ESM-specific advice to this text.
  jsbytecode* pc = nullptr;
  JS::RootedScript script(cx, cx->currentScript(&pc, JSContext::AllowCrossRealm::Allow));
  if (!script || !pc) return true;
  const auto op = JSOp(*pc);
  if (op != JSOp::StrictSetName && op != JSOp::StrictSetGName) return true;
  JS::RootedString name(cx, script->getName(pc));
  js::JSStringBuilder builder(cx);
  if (!builder.append(name) || !builder.append(diagnostics::kUndefinedBindingSuffix)) return false;
  JS::RootedString message(cx, builder.finishString());
  if (!message) return false;
  return JS_DefineProperty(cx, target, "message", message, 0);
}
// Recover a property key from its SpiderMonkey source form (ValueToSource,
// as js::IdToPrintableUTF8 formats keys in messages) in the form V8 prints
// keys: strings and indices bare, symbols as Symbol(<description>). Returns
// false for a form it does not know, so the caller keeps the engine's text.
bool PropertyKeyFromSource(std::u16string_view source, std::u16string* out) {
  if (source.empty()) return false;
  if (source.front() == u'"') return UnquoteSourceString(source, out);
  bool index = true;
  for (char16_t c : source) index &= c >= u'0' && c <= u'9';
  if (index) { out->assign(source); return true; }
  constexpr std::u16string_view kUnique = u"Symbol(", kRegistered = u"Symbol.for(";
  std::u16string_view description;
  if (source.substr(0, kRegistered.size()) == kRegistered) description = source.substr(kRegistered.size());
  else if (source.substr(0, kUnique.size()) == kUnique) description = source.substr(kUnique.size());
  else if (source.substr(0, 7) == u"Symbol.") {
    // A well-known symbol's source form is its description.
    out->assign(u"Symbol(").append(source).append(u")");
    return true;
  } else return false;
  if (description.empty() || description.back() != u')') return false;
  description.remove_suffix(1);
  out->assign(u"Symbol(");
  if (!description.empty() && !UnquoteSourceString(description, out)) return false;
  out->push_back(u')');
  return true;
}

// The property operation of the bytecode being executed, for engine errors
// whose report does not say which operation failed but whose V8 text does.
// A native caller (Object.defineProperty, Reflect.set, an addon) is at its
// call instruction, so its errors are Other.
enum class PropertyOperation { Other, Read, Write, Define, Delete };
PropertyOperation CurrentPropertyOperation(JSContext* cx) {
  jsbytecode* pc = nullptr;
  JSScript* script = cx->currentScript(&pc, JSContext::AllowCrossRealm::Allow);
  if (!script || !pc) return PropertyOperation::Other;
  switch (JSOp(*pc)) {
    case JSOp::GetProp: case JSOp::GetElem: case JSOp::GetPropSuper: case JSOp::GetElemSuper:
      return PropertyOperation::Read;
    case JSOp::SetProp: case JSOp::StrictSetProp: case JSOp::SetElem: case JSOp::StrictSetElem:
    case JSOp::SetPropSuper: case JSOp::StrictSetPropSuper: case JSOp::SetElemSuper:
    case JSOp::StrictSetElemSuper:
      return PropertyOperation::Write;
    // Class fields are defined with these, so they reach existing objects.
    case JSOp::InitProp: case JSOp::InitHiddenProp: case JSOp::InitLockedProp:
    case JSOp::InitElem: case JSOp::InitHiddenElem: case JSOp::InitLockedElem:
      return PropertyOperation::Define;
    case JSOp::DelProp: case JSOp::StrictDelProp: case JSOp::DelElem: case JSOp::StrictDelElem:
      return PropertyOperation::Delete;
    default:
      return PropertyOperation::Other;
  }
}

// The arithmetic instruction being executed, if any: V8 words a refused BigInt
// by the operator, and by the conversion where there is none.
JSOp CurrentOperation(JSContext* cx) {
  jsbytecode* pc = nullptr;
  JSScript* script = cx->currentScript(&pc, JSContext::AllowCrossRealm::Allow);
  return script && pc ? JSOp(*pc) : JSOp::Nop;
}
bool IsUnsignedShift(JSContext* cx, std::u16string_view) { return CurrentOperation(cx) == JSOp::Ursh; }
bool IsBinaryArithmetic(JSContext* cx, std::u16string_view) {
  switch (CurrentOperation(cx)) {
    case JSOp::Add: case JSOp::Sub: case JSOp::Mul: case JSOp::Div: case JSOp::Mod: case JSOp::Pow:
    case JSOp::BitAnd: case JSOp::BitOr: case JSOp::BitXor: case JSOp::Lsh: case JSOp::Rsh:
      return true;
    default:
      return false;
  }
}
// Temporal's valueOf methods refuse every conversion with the same error; V8
// tells the caller to use compare() instead, so the engine's text, which names
// the class, is the better one to keep.
bool IsNotTemporal(JSContext*, std::u16string_view source) {
  for (std::u16string_view name : {u"Duration", u"Instant", u"PlainDate", u"PlainDateTime", u"PlainMonthDay",
                                   u"PlainTime", u"PlainYearMonth", u"ZonedDateTime"}) {
    if (source == name) return false;
  }
  return true;
}

struct EngineMessageRule {
  unsigned errorNumber;
  // When set, the rule applies only if the message's {1} field, SpiderMonkey's
  // explanation of the refusal, is exactly this text.
  const char* details;
  const char* text;
  // When set, decides from the message's {0} field whether the rule applies.
  bool (*applies)(JSContext* cx, std::u16string_view source) = nullptr;
};

// SpiderMonkey's text for the {1} explanations that V8 reports with texts of
// their own (ScriptedProxyHandler::defineProperty, step 16b and the step
// after it). The compat test covers both, so a change in the engine's wording
// fails there instead of silently selecting the generic text.
constexpr char kDefineConfigurableAsNonConfigurable[] =
    "proxy can't define an existing configurable property as non-configurable";
constexpr char kDefineWritableAsNonWritable[] =
    "proxy can't define an existing non-configurable writable property as non-writable";

// Object-model refusals and engine limits that SpiderMonkey and V8 word
// differently, Node code and tests observing V8's text. Each SpiderMonkey
// error number here comes from exactly one operation (for proxies, one trap)
// or one limit, so the number and the key are all V8's text needs; rules are
// tried in order. A rule keeps the error's type, which the engine's message
// table gives for its number. Kept in the engine's
// words: JSMSG_CANT_REPORT_E_AS_NE and JSMSG_CANT_REPORT_NC_AS_NE (raised by
// the getOwnPropertyDescriptor, has and ownKeys traps alike),
// JSMSG_PROXY_REVOKED (V8 names the operation), JSMSG_MUST_REPORT_SAME_VALUE,
// JSMSG_MUST_REPORT_UNDEFINED, JSMSG_PROXY_EXTENSIBILITY and
// JSMSG_PROXY_CONSTRUCT_OBJECT (V8 prints values the message lacks),
// JSMSG_CANT_DELETE (also the ordinary delete operator's error), and
// JSMSG_PROXY_SETPROTOTYPEOF_RETURNED_FALSE (V8's text differs by caller:
// Object.setPrototypeOf adds "for property 'undefined'", the runtime path
// does not).
constexpr EngineMessageRule kEngineMessageRules[] = {
    {JSMSG_CANT_REDEFINE_PROP, nullptr, diagnostics::kRedefineDisallowed},
    {JSMSG_CANT_DEFINE_NEW, nullptr, diagnostics::kProxyDefinePropertyNonExtensible},
    {JSMSG_CANT_DEFINE_NE_AS_NC, nullptr, diagnostics::kProxyDefinePropertyNonConfigurable},
    {JSMSG_CANT_DEFINE_INVALID, kDefineConfigurableAsNonConfigurable,
     diagnostics::kProxyDefinePropertyNonConfigurable},
    {JSMSG_CANT_DEFINE_INVALID, kDefineWritableAsNonWritable,
     diagnostics::kProxyDefinePropertyNonConfigurableWritable},
    {JSMSG_CANT_DEFINE_INVALID, nullptr, diagnostics::kProxyDefinePropertyIncompatible},
    {JSMSG_PROXY_DEFINE_RETURNED_FALSE, nullptr, diagnostics::kProxyDefinePropertyFalsish},
    {JSMSG_CANT_DELETE_NON_EXTENSIBLE, nullptr, diagnostics::kProxyDeletePropertyNonExtensible},
    {JSMSG_PROXY_DELETE_RETURNED_FALSE, nullptr, diagnostics::kProxyDeletePropertyFalsish},
    {JSMSG_PROXY_GETOWN_OBJORUNDEF, nullptr, diagnostics::kProxyGetOwnPropertyDescriptorInvalid},
    {JSMSG_CANT_REPORT_INVALID, nullptr, diagnostics::kProxyGetOwnPropertyDescriptorIncompatible},
    {JSMSG_CANT_REPORT_NE_AS_NC, nullptr, diagnostics::kProxyGetOwnPropertyDescriptorNonConfigurable},
    {JSMSG_CANT_REPORT_C_AS_NC, nullptr, diagnostics::kProxyGetOwnPropertyDescriptorNonConfigurable},
    {JSMSG_CANT_REPORT_W_AS_NW, nullptr,
     diagnostics::kProxyGetOwnPropertyDescriptorNonConfigurableWritable},
    {JSMSG_BAD_GETPROTOTYPEOF_TRAP_RETURN, nullptr, diagnostics::kProxyGetPrototypeOfInvalid},
    {JSMSG_INCONSISTENT_GETPROTOTYPEOF_TRAP, nullptr, diagnostics::kProxyGetPrototypeOfNonExtensible},
    {JSMSG_CANT_SKIP_NC, nullptr, diagnostics::kProxyOwnKeysMissing},
    {JSMSG_CANT_REPORT_NEW, nullptr, diagnostics::kProxyOwnKeysNonExtensible},
    {JSMSG_OWNKEYS_DUPLICATE, nullptr, diagnostics::kProxyOwnKeysDuplicateEntries},
    {JSMSG_CANT_REPORT_AS_NON_EXTENSIBLE, nullptr, diagnostics::kProxyPreventExtensionsExtensible},
    {JSMSG_PROXY_PREVENTEXTENSIONS_RETURNED_FALSE, nullptr,
     diagnostics::kProxyPreventExtensionsFalsish},
    {JSMSG_CANT_SET_NW_NC, nullptr, diagnostics::kProxySetFrozenData},
    {JSMSG_CANT_SET_WO_SETTER, nullptr, diagnostics::kProxySetFrozenAccessor},
    {JSMSG_PROXY_SET_RETURNED_FALSE, nullptr, diagnostics::kProxySetFalsish},
    {JSMSG_INCONSISTENT_SETPROTOTYPEOF_TRAP, nullptr, diagnostics::kProxySetPrototypeOfNonExtensible},
    // A RangeError: a BigInt past the engine's size limit. The limits differ
    // (V8 allows 2^30 bits, SpiderMonkey 2^20); the text names the condition.
    {JSMSG_BIGINT_TOO_LARGE, nullptr, diagnostics::kBigIntTooBig},

    // Common mistakes in ordinary code. Programs show these texts, match them
    // and compare them in tests, and people search for them.
    // Conversions.
    {JSMSG_CANT_CONVERT_TO, "object", diagnostics::kNullishToObject},
    {JSMSG_CANT_CONVERT_TO, "BigInt", "Cannot convert {0} to a BigInt"},
    {JSMSG_CANT_CONVERT_TO, "primitive type", diagnostics::kObjectToPrimitive, IsNotTemporal},
    {JSMSG_CANT_CONVERT_TO, "string", diagnostics::kObjectToPrimitive},
    {JSMSG_CANT_CONVERT_TO, "number", diagnostics::kObjectToPrimitive},
    {JSMSG_TOPRIMITIVE_RETURNED_OBJECT, nullptr, diagnostics::kObjectToPrimitive},
    {JSMSG_SYMBOL_TO_NUMBER, nullptr, "Cannot convert a Symbol value to a number"},
    {JSMSG_NONINTEGER_NUMBER_TO_BIGINT, nullptr,
     "The number {0} cannot be converted to a BigInt because it is not an integer"},
    // V8 reports a shift of two BigInts this way, and one of a BigInt and a
    // number as mixing types. The engine does not say which it was.
    {JSMSG_BIGINT_TO_NUMBER, nullptr, "BigInts have no unsigned right shift, use >> instead", IsUnsignedShift},
    {JSMSG_BIGINT_TO_NUMBER, nullptr, "Cannot mix BigInt and other types, use explicit conversions",
     IsBinaryArithmetic},
    {JSMSG_BIGINT_TO_NUMBER, nullptr, "Cannot convert a BigInt value to a number"},
    {JSMSG_BIGINT_DIVISION_BY_ZERO, nullptr, "Division by zero"},
    {JSMSG_BIGINT_NEGATIVE_EXPONENT, nullptr, "Exponent must be positive"},
    // Bindings and classes.
    {JSMSG_BAD_CONST_ASSIGN, nullptr, "Assignment to constant variable."},
    {JSMSG_UNINITIALIZED_LEXICAL, nullptr, "Cannot access '{0}' before initialization"},
    {JSMSG_UNINITIALIZED_THIS, nullptr,
     "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"},
    {JSMSG_REINIT_THIS, nullptr, "Super constructor may only be called once"},
    {JSMSG_BAD_DERIVED_RETURN, nullptr, "Derived constructors may only return object or undefined"},
    {JSMSG_CANT_SET_PROTO_CYCLE, nullptr, "Cyclic __proto__ value"},
    {JSMSG_NESTING_GENERATOR, nullptr, "Generator is already running"},
    {JSMSG_IN_STRING, nullptr, "Cannot use 'in' operator to search for '{0}' in {1}"},
    // Built-in functions.
    {JSMSG_BAD_ARRAY_LENGTH, nullptr, "Invalid array length"},
    {JSMSG_EMPTY_ARRAY_REDUCE, nullptr, "Reduce of empty array with no initial value"},
    // The engine reports a missing callback this way.
    {JSMSG_MISSING_FUN_ARG, nullptr, "undefined is not a function"},
    {JSMSG_BAD_URI, nullptr, "URI malformed"},
    {JSMSG_INVALID_DATE, nullptr, "Invalid time value"},
    {JSMSG_DATE_NOT_FINITE, nullptr, "Invalid time value"},
    // V8 goes on to describe the path of the cycle.
    {JSMSG_JSON_CYCLIC_VALUE, nullptr, "Converting circular structure to JSON"},
    {JSMSG_BIGINT_NOT_SERIALIZABLE, nullptr, "Do not know how to serialize a BigInt"},
    {JSMSG_BAD_RADIX, nullptr, "toString() radix argument must be between 2 and 36"},
    {JSMSG_NOT_A_CODEPOINT, nullptr, "Invalid code point {0}"},
    {JSMSG_INVALID_NORMALIZE_FORM, nullptr, "The normalization form should be one of NFC, NFD, NFKC, NFKD."},
    {JSMSG_REQUIRES_GLOBAL_REGEXP, nullptr, "String.prototype.{0} called with a non-global RegExp argument"},
    {JSMSG_INVALID_LANGUAGE_TAG, nullptr, "Invalid language tag: {0}"},
    {JSMSG_OFFSET_OUT_OF_DATAVIEW, nullptr, "Offset is outside the bounds of the DataView"},
    {JSMSG_WEAKMAP_KEY_CANT_BE_HELD_WEAKLY, nullptr, diagnostics::kInvalidWeakMapKey},
    {JSMSG_WEAKMAP_KEY_MUST_BE_AN_OBJECT, nullptr, diagnostics::kInvalidWeakMapKey},
    {JSMSG_BAD_WEAKMAP_KEY, nullptr, diagnostics::kInvalidWeakMapKey},
    {JSMSG_WEAKSET_VAL_CANT_BE_HELD_WEAKLY, nullptr, diagnostics::kInvalidWeakSetValue},
    {JSMSG_WEAKSET_VAL_MUST_BE_AN_OBJECT, nullptr, diagnostics::kInvalidWeakSetValue},
    {JSMSG_BAD_WEAKREF_TARGET, nullptr, "WeakRef: invalid target"},
    {JSMSG_CANNOT_RESOLVE_PROMISE_WITH_ITSELF, nullptr, "Chaining cycle detected for promise #<Promise>"},
    {JSMSG_PROMISE_ANY_REJECTION, nullptr, "All promises were rejected"},
};

// A field of an engine message in the form V8 prints it: a property key, or a
// name, number or other word that both engines print alike.
bool EngineFieldText(std::u16string_view source, std::u16string* out) {
  if (PropertyKeyFromSource(source, out)) return true;
  if (source.empty()) return false;
  constexpr std::u16string_view kExpression = u" \t\r\n\"'`()[]{}<>,;:";
  if (source.find_first_of(kExpression) != std::u16string_view::npos) return false;
  out->assign(source);
  return true;
}

// Splits an engine message into its {0} and {1} fields by matching it against
// the error number's format string. A field the format lacks stays empty.
bool SplitEngineMessage(std::u16string_view text, std::string_view format,
                        std::u16string_view* first, std::u16string_view* second) {
  auto equals = [](std::u16string_view wide, std::string_view ascii) {
    if (wide.size() != ascii.size()) return false;
    for (size_t i = 0; i < ascii.size(); ++i) if (wide[i] != char16_t(ascii[i])) return false;
    return true;
  };
  const size_t field0 = format.find("{0}");
  if (field0 == std::string_view::npos) return equals(text, format);
  const size_t field1 = format.find("{1}");
  MOZ_RELEASE_ASSERT(field1 == std::string_view::npos || field1 > field0);
  const std::string_view prefix = format.substr(0, field0);
  const std::string_view suffix = format.substr(field1 == std::string_view::npos ? field0 + 3 : field1 + 3);
  if (text.size() < prefix.size() + suffix.size() || !equals(text.substr(0, prefix.size()), prefix) ||
      !equals(text.substr(text.size() - suffix.size()), suffix)) return false;
  std::u16string_view fields = text.substr(prefix.size(), text.size() - prefix.size() - suffix.size());
  if (field1 == std::string_view::npos) { *first = fields; return true; }
  // The explanation in {1} is engine text without the separator; a key's
  // source form may contain it, so split at its last occurrence.
  const std::string_view middle = format.substr(field0 + 3, field1 - field0 - 3);
  for (size_t at = fields.size() >= middle.size() ? fields.size() - middle.size() + 1 : 0; at-- > 0;) {
    if (equals(fields.substr(at, middle.size()), middle)) {
      *first = fields.substr(0, at);
      *second = fields.substr(at + middle.size());
      return true;
    }
  }
  return false;
}

// Rewrites an engine error listed in kEngineMessageRules in V8's words. An
// error keeps only its number, so the key comes from the engine's own
// message; a message that does not parse keeps the engine's text.
bool NormalizeEngineMessage(JSContext* cx, JS::HandleObject target,
                            JS::HandleObject captureMap) {
  if (!target->is<js::ErrorObject>()) return true;
  auto& error = target->as<js::ErrorObject>();
  const auto* report = error.getErrorReport();
  if (!report) return true;
  bool listed = false;
  for (const auto& rule : kEngineMessageRules) listed |= rule.errorNumber == report->errorNumber;
  if (!listed) return true;
  // An error the engine reported has the type its message table gives.
  const JSErrorFormatString* format = js::GetErrorMessage(nullptr, report->errorNumber);
  if (error.type() != JSExnType(format->exnType)) return true;
  JS::RootedValue key(cx, JS::ObjectValue(*target));
  JS::RootedValue existing(cx);
  if (!JS::GetWeakMapEntry(cx, captureMap, key, &existing)) return false;
  if (!existing.isUndefined()) return true;

  JS::RootedString message(cx, error.getMessage());
  if (!message) return true;
  JSLinearString* linear = JS_EnsureLinearString(cx, message);
  if (!linear) return false;
  std::u16string text(JS::GetLinearStringLength(linear), u'\0');
  JS::CopyLinearStringChars(text.data(), linear, text.size());
  std::u16string_view source, details;
  if (!SplitEngineMessage(text, format->format, &source, &details)) return true;
  for (const auto& rule : kEngineMessageRules) {
    if (rule.errorNumber != report->errorNumber) continue;
    if (rule.details) {
      std::string_view expected(rule.details);
      if (details.size() != expected.size()) continue;
      bool same = true;
      for (size_t i = 0; i < expected.size(); ++i) same &= details[i] == char16_t(expected[i]);
      if (!same) continue;
    }
    if (rule.applies && !rule.applies(cx, source)) continue;
    std::u16string rewritten;
    for (std::string_view templ(rule.text); !templ.empty();) {
      const bool first = templ.substr(0, 3) == "{0}";
      if (first || templ.substr(0, 3) == "{1}") {
        std::u16string field;
        if (!EngineFieldText(first ? source : details, &field)) return true;
        rewritten.append(field);
        templ.remove_prefix(3);
        continue;
      }
      rewritten.push_back(char16_t(templ.front()));
      templ.remove_prefix(1);
    }
    JS::RootedString replacement(cx, JS_NewUCStringCopyN(cx, rewritten.data(), rewritten.size()));
    if (!replacement) return false;
    return JS_DefineProperty(cx, target, "message", replacement, 0);
  }
  return true;
}
// Length of the SpiderMonkey source form of a property key (ValueToSource,
// as ReportIsNullOrUndefinedForPropertyAccess formats keys) at the start of
// text: a quoted string, an index, or a symbol. Zero when there is none.
size_t KeySourceLength(std::u16string_view text) {
  auto quoted = [&](size_t at) -> size_t {
    if (at >= text.size() || text[at] != u'"') return 0;
    for (size_t i = at + 1; i < text.size(); ++i) {
      if (text[i] == u'\\') { ++i; continue; }
      if (text[i] == u'"') return i + 1;
    }
    return 0;
  };
  if (text.empty()) return 0;
  if (text[0] == u'"') return quoted(0);
  if (text[0] >= u'0' && text[0] <= u'9') {
    size_t i = 0;
    while (i < text.size() && text[i] >= u'0' && text[i] <= u'9') ++i;
    return i;
  }
  for (std::u16string_view open : {std::u16string_view(u"Symbol.for("), std::u16string_view(u"Symbol(")}) {
    if (text.substr(0, open.size()) != open) continue;
    const size_t at = open.size();
    if (at < text.size() && text[at] == u')') return at + 1;
    const size_t end = quoted(at);
    return end && end < text.size() && text[end] == u')' ? end + 1 : 0;
  }
  constexpr std::u16string_view kWellKnown = u"Symbol.";
  if (text.substr(0, kWellKnown.size()) != kWellKnown) return 0;
  size_t i = kWellKnown.size();
  while (i < text.size() && ((text[i] >= u'a' && text[i] <= u'z') || (text[i] >= u'A' && text[i] <= u'Z'))) ++i;
  return i > kWellKnown.size() ? i : 0;
}

bool StartsWithAscii(std::u16string_view text, std::string_view ascii) {
  if (text.size() < ascii.size()) return false;
  for (size_t i = 0; i < ascii.size(); ++i) if (text[i] != char16_t(ascii[i])) return false;
  return true;
}

// Builds V8's text from a template whose {0} is the key, from a key's
// SpiderMonkey source form. False when the key does not parse.
bool KeyMessage(std::string_view templ, std::u16string_view source, std::u16string* out) {
  std::u16string name;
  if (!PropertyKeyFromSource(source, &name)) return false;
  const size_t field = templ.find("{0}");
  for (char c : templ.substr(0, field)) out->push_back(char16_t(c));
  if (field == std::string_view::npos) return true;
  out->append(name);
  for (char c : templ.substr(field + 3)) out->push_back(char16_t(c));
  return true;
}

// SpiderMonkey refuses a new property on a non-extensible object as "can't
// define property <key>: <class> is not extensible"
// (JSMSG_CANT_DEFINE_PROP_OBJECT_NOT_EXTENSIBLE), whether an assignment or a
// definition added it. V8, whose text Node's code and tests observe, names
// the operation: "Cannot add property x, object is not extensible" for an
// assignment, "Cannot define property x, ..." for a definition. Read the
// operation from the bytecode being executed, as the nullish rewrite does;
// a native caller keeps the engine's text.
bool NormalizeNonExtensibleMessage(JSContext* cx, JS::HandleObject target,
                                   JS::HandleObject captureMap) {
  if (!target->is<js::ErrorObject>()) return true;
  auto& error = target->as<js::ErrorObject>();
  if (error.type() != JSEXN_TYPEERR) return true;
  const auto* report = error.getErrorReport();
  if (!report || report->errorNumber != JSMSG_CANT_DEFINE_PROP_OBJECT_NOT_EXTENSIBLE) return true;
  JS::RootedValue key(cx, JS::ObjectValue(*target));
  JS::RootedValue existing(cx);
  if (!JS::GetWeakMapEntry(cx, captureMap, key, &existing)) return false;
  if (!existing.isUndefined()) return true;

  const char* templ = nullptr;
  switch (CurrentPropertyOperation(cx)) {
    case PropertyOperation::Write: templ = diagnostics::kAddPropertyNonExtensible; break;
    case PropertyOperation::Define: templ = diagnostics::kDefinePropertyNonExtensible; break;
    default: return true;
  }

  JS::RootedString message(cx, error.getMessage());
  if (!message) return true;
  JSLinearString* linear = JS_EnsureLinearString(cx, message);
  if (!linear) return false;
  std::u16string text(JS::GetLinearStringLength(linear), u'\0');
  JS::CopyLinearStringChars(text.data(), linear, text.size());
  // The format puts the key ({1}) first, after "can't define property ";
  // parse its source form there, since a key may contain the separator.
  const std::string_view format(js::GetErrorMessage(nullptr, report->errorNumber)->format);
  const std::string_view prefix = format.substr(0, format.find("{1}"));
  std::u16string_view rest(text);
  if (!StartsWithAscii(rest, prefix)) return true;
  rest.remove_prefix(prefix.size());
  const size_t keyLength = KeySourceLength(rest);
  if (!keyLength || !StartsWithAscii(rest.substr(keyLength), ": ")) return true;
  std::u16string rewritten;
  if (!KeyMessage(templ, rest.substr(0, keyLength), &rewritten)) return true;
  JS::RootedString replacement(cx, JS_NewUCStringCopyN(cx, rewritten.data(), rewritten.size()));
  if (!replacement) return false;
  return JS_DefineProperty(cx, target, "message", replacement, 0);
}

// SpiderMonkey reports a property access on undefined or null as "can't
// access property <key> of <value>" (JSMSG_PROPERTY_FAIL) or "can't access
// property <key>, <expression> is <value>" (JSMSG_PROPERTY_FAIL_EXPR), the
// same text for reads and writes. V8, whose text Node's code and tests
// observe, names the operation: "Cannot read properties of undefined
// (reading 'x')" or "Cannot set properties of null (setting 'x')". The report
// does not say which operation failed, so read it from the bytecode being
// executed, as the undeclared-binding rewrite does; any other operation, a
// native caller among them, keeps the engine's text. V8 words a read of
// Symbol.iterator as an iteration error; NormalizeDestructuringMessage does
// that one.
bool NormalizeNullishPropertyMessage(JSContext* cx, JS::HandleObject target,
                                     JS::HandleObject captureMap) {
  if (!target->is<js::ErrorObject>()) return true;
  auto& error = target->as<js::ErrorObject>();
  if (error.type() != JSEXN_TYPEERR) return true;
  const auto* report = error.getErrorReport();
  if (!report || (report->errorNumber != JSMSG_PROPERTY_FAIL &&
                  report->errorNumber != JSMSG_PROPERTY_FAIL_EXPR)) return true;
  JS::RootedValue key(cx, JS::ObjectValue(*target));
  JS::RootedValue existing(cx);
  if (!JS::GetWeakMapEntry(cx, captureMap, key, &existing)) return false;
  if (!existing.isUndefined()) return true;

  const char* templ = nullptr;
  switch (CurrentPropertyOperation(cx)) {
    case PropertyOperation::Read: templ = diagnostics::kNullishPropertyRead; break;
    case PropertyOperation::Write: templ = diagnostics::kNullishPropertyWrite; break;
    case PropertyOperation::Delete: templ = diagnostics::kNullishToObject; break;
    default: return true;
  }

  JS::RootedString message(cx, error.getMessage());
  if (!message) return true;
  JSLinearString* linear = JS_EnsureLinearString(cx, message);
  if (!linear) return false;
  std::u16string text(JS::GetLinearStringLength(linear), u'\0');
  JS::CopyLinearStringChars(text.data(), linear, text.size());
  // Both formats begin "can't access property {0}"; parse the key's source
  // form from there, since a key or an expression may contain the separators.
  const std::string_view format(js::GetErrorMessage(nullptr, report->errorNumber)->format);
  const std::string_view prefix = format.substr(0, format.find("{0}"));
  std::u16string_view rest(text);
  if (!StartsWithAscii(rest, prefix)) return true;
  rest.remove_prefix(prefix.size());
  const size_t keyLength = KeySourceLength(rest);
  if (!keyLength) return true;
  const std::u16string_view source = rest.substr(0, keyLength);
  rest.remove_prefix(keyLength);
  std::string_view value;
  for (std::string_view kind : {std::string_view("undefined"), std::string_view("null")}) {
    const std::string tail = std::string(report->errorNumber == JSMSG_PROPERTY_FAIL ? " of " : " is ") + std::string(kind);
    if (rest.size() < tail.size() || !StartsWithAscii(rest.substr(rest.size() - tail.size()), tail)) continue;
    if (report->errorNumber == JSMSG_PROPERTY_FAIL ? rest.size() == tail.size() : StartsWithAscii(rest, ", ")) value = kind;
  }
  if (value.empty()) return true;
  if (templ == diagnostics::kNullishPropertyRead && source == u"Symbol.iterator") return true;
  std::u16string name;
  if (!PropertyKeyFromSource(source, &name)) return true;

  std::u16string rewritten;
  for (std::string_view t(templ); !t.empty();) {
    if (t.substr(0, 3) == "{0}") { rewritten.append(name); t.remove_prefix(3); continue; }
    if (t.substr(0, 3) == "{1}") { for (char c : value) rewritten.push_back(char16_t(c)); t.remove_prefix(3); continue; }
    rewritten.push_back(char16_t(t.front()));
    t.remove_prefix(1);
  }
  JS::RootedString replacement(cx, JS_NewUCStringCopyN(cx, rewritten.data(), rewritten.size()));
  if (!replacement) return false;
  return JS_DefineProperty(cx, target, "message", replacement, 0);
}
// What the bytecode around an iterator's creation is for. The engine compiles
// each construct to one fixed sequence (BytecodeEmitter::emitIterator and its
// callers).
enum class IteratorUse { Other, Loop, CallSpread, Pattern };
IteratorUse CurrentIteratorUse(JSScript* script, jsbytecode* pc) {
  auto next = [&]() {
    pc += js::GetBytecodeLength(pc);
    return pc < script->codeEnd() ? JSOp(*pc) : JSOp::Nop;
  };
  auto isCall = [](JSOp op) { return op == JSOp::CallIter || op == JSOp::CallContentIter; };
  // The read of Symbol.iterator, or the call of what it gave.
  if (JSOp(*pc) == JSOp::GetElem) {
    if (next() != JSOp::Swap || !isCall(next())) return IteratorUse::Other;
  } else if (!isCall(JSOp(*pc))) {
    return IteratorUse::Other;
  }
  for (JSOp op : {JSOp::CheckIsObj, JSOp::Dup, JSOp::GetProp, JSOp::Swap}) {
    if (next() != op) return IteratorUse::Other;
  }
  switch (next()) {
    case JSOp::LoopHead: case JSOp::Pick: return IteratorUse::Loop;  // for-of; [...x]
    case JSOp::NewArray: return IteratorUse::CallSpread;             // f(...x)
    case JSOp::False: case JSOp::Swap: return IteratorUse::Pattern;  // [a] = x; [] = x
    default: return IteratorUse::Other;                              // yield*
  }
}

// Where the value that a pattern takes apart comes from, as far as V8's text
// depends on it.
struct PatternSource {
  bool member = false;   // A property that an enclosing object pattern read.
  bool element = false;  // Inside an array pattern, not directly in a loop head.
};
PatternSource CurrentPatternSource(JSScript* script, jsbytecode* pc) {
  PatternSource source;
  JSOp previous = JSOp::Nop, beforePrevious = JSOp::Nop;
  for (jsbytecode* at = script->code(); at < pc; at += js::GetBytecodeLength(at)) {
    beforePrevious = previous;
    previous = JSOp(*at);
    if (previous == JSOp::TryDestructuring) source.element = true;
    if (previous == JSOp::LoopHead) source.element = false;
  }
  source.member = previous == JSOp::GetProp &&
                  (beforePrevious == JSOp::Dup || beforePrevious == JSOp::DupAt);
  return source;
}

// The first property an object pattern reads, from the bytecode after its
// check for undefined and null (BytecodeEmitter::emitDestructuringOpsObject).
// The name stays empty for {}, a rest element and a computed name.
void FirstPatternProperty(JSScript* script, jsbytecode* pc,
                          JS::MutableHandleString name, std::u16string* index, bool* hasDefault) {
  auto step = [&]() {
    pc += js::GetBytecodeLength(pc);
    return pc < script->codeEnd() ? JSOp(*pc) : JSOp::Nop;
  };
  int32_t number = 0;
  for (JSOp op = step();; op = step()) {
    switch (op) {
      // The names a rest element leaves out, and the variable to assign to.
      case JSOp::NewInit: case JSOp::NewObject: case JSOp::Object: case JSOp::Undefined:
      case JSOp::InitProp: case JSOp::InitElem: case JSOp::Swap: case JSOp::Dup: case JSOp::DupAt:
      case JSOp::BindName: case JSOp::BindUnqualifiedName: case JSOp::BindUnqualifiedGName: case JSOp::BindVar:
        continue;
      case JSOp::Zero: number = 0; continue;
      case JSOp::One: number = 1; continue;
      case JSOp::Int8: number = GET_INT8(pc); continue;
      case JSOp::Uint16: number = GET_UINT16(pc); continue;
      case JSOp::Uint24: number = int32_t(GET_UINT24(pc)); continue;
      case JSOp::Int32: number = GET_INT32(pc); continue;
      case JSOp::GetElem:
        for (char c : std::to_string(number)) index->push_back(char16_t(c));
        break;
      case JSOp::GetProp:
        name.set(script->getName(pc));
        break;
      default:
        return;
    }
    *hasDefault = step() == JSOp::Dup && step() == JSOp::StrictConstantEq;  // DefaultEmitter
    return;
  }
}

// Code that takes undefined or null apart, or iterates over it, is among the
// most common mistakes in JavaScript, and V8's texts for it are widely known:
// "Cannot destructure property 'a' of 'x' as it is undefined." and "undefined
// is not iterable". SpiderMonkey says "x is undefined" and "can't access
// property Symbol.iterator, x is undefined". V8's text also depends on the
// construct and on where the value came from, which the bytecode around the
// failing instruction shows. Where V8 prints an artifact of its own source
// printer, such as "(intermediate value)(intermediate value)" for a parameter
// with a default, this prints the value.
bool NormalizeDestructuringMessage(JSContext* cx, JS::HandleObject target,
                                   JS::HandleObject captureMap) {
  if (!target->is<js::ErrorObject>()) return true;
  auto& error = target->as<js::ErrorObject>();
  if (error.type() != JSEXN_TYPEERR) return true;
  const auto* report = error.getErrorReport();
  if (!report) return true;
  const unsigned number = report->errorNumber;
  const bool iteratorRead = number == JSMSG_PROPERTY_FAIL || number == JSMSG_PROPERTY_FAIL_EXPR;
  const bool pattern = number == JSMSG_UNEXPECTED_TYPE || number == JSMSG_NO_PROPERTIES;
  if (!iteratorRead && !pattern && number != JSMSG_NOT_ITERABLE) return true;
  jsbytecode* pc = nullptr;
  JS::RootedScript script(cx, cx->currentScript(&pc, JSContext::AllowCrossRealm::Allow));
  if (!script || !pc || (pattern && JSOp(*pc) != JSOp::CheckObjCoercible)) return true;
  JS::RootedValue key(cx, JS::ObjectValue(*target));
  JS::RootedValue existing(cx);
  if (!JS::GetWeakMapEntry(cx, captureMap, key, &existing)) return false;
  if (!existing.isUndefined()) return true;

  JS::RootedString message(cx, error.getMessage());
  if (!message) return true;
  JSLinearString* linear = JS_EnsureLinearString(cx, message);
  if (!linear) return false;
  std::u16string text(JS::GetLinearStringLength(linear), u'\0');
  JS::CopyLinearStringChars(text.data(), linear, text.size());

  // Take the expression, and the value if the engine names it, from the text.
  std::u16string_view expression(text);
  auto removeSuffix = [&](std::u16string_view suffix) {
    if (!expression.ends_with(suffix)) return false;
    expression.remove_suffix(suffix.size());
    return true;
  };
  std::u16string value;
  if (number == JSMSG_NOT_ITERABLE) {
    if (!removeSuffix(u" is not iterable")) return true;
  } else {
    if (iteratorRead) {
      constexpr std::u16string_view kRead = u"can't access property Symbol.iterator";
      if (!expression.starts_with(kRead)) return true;
      expression.remove_prefix(kRead.size());
      const std::u16string_view separator = number == JSMSG_PROPERTY_FAIL ? u" of " : u", ";
      if (!expression.starts_with(separator)) return true;
      expression.remove_prefix(separator.size());
    } else if (number == JSMSG_NO_PROPERTIES && !removeSuffix(u" has no properties")) {
      return true;
    }
    value = expression.ends_with(u"null") ? u"null" : u"undefined";
    const bool named = number == JSMSG_PROPERTY_FAIL_EXPR || number == JSMSG_UNEXPECTED_TYPE;
    if (named ? !removeSuffix(u" is " + value) : expression != value) return true;
  }
  // V8 describes a value it has no expression for by its type.
  const std::u16string described = value == u"null" ? u"object null" : value;
  const bool parameter = expression == u"(destructured parameter)";
  // The engine's name for a value that a loop or an array pattern took from
  // an iterator. V8 calls the loop's own variable ".for".
  const bool iterated = expression.ends_with(u"[Symbol.iterator]().next().value");

  std::u16string rewritten;
  if (pattern) {
    const PatternSource source = CurrentPatternSource(script, pc);
    JS::RootedString name(cx);
    std::u16string property;
    bool hasDefault = false;
    FirstPatternProperty(script, pc, &name, &property, &hasDefault);
    if (name) {
      JSLinearString* chars = JS_EnsureLinearString(cx, name);
      if (!chars) return false;
      property.resize(JS::GetLinearStringLength(chars));
      JS::CopyLinearStringChars(property.data(), chars, property.size());
    }
    if (source.member || (iterated && source.element) || hasDefault) {
      if (property.empty()) return true;
      rewritten = u"Cannot read properties of " + value + u" (reading '" + property + u"')";
    } else {
      std::u16string subject(expression);
      if (parameter) subject = described;
      if (iterated) subject = u".for";
      for (size_t at = 0; (at = subject.find(u"()", at)) != std::u16string::npos;) subject.replace(at, 2, u"(...)");
      rewritten = u"Cannot destructure ";
      if (!property.empty()) rewritten += u"property '" + property + u"' of ";
      rewritten += u"'" + subject + u"' as it is " + value + u".";
    }
  } else {
    // Array.from and other built-in functions written in JavaScript.
    const IteratorUse use = script->selfHosted() ? IteratorUse::Other : CurrentIteratorUse(script, pc);
    std::u16string subject(expression);
    if (use == IteratorUse::Pattern && iterated && !CurrentPatternSource(script, pc).element) subject = u".for";
    auto isIdentifier = [](std::u16string_view text) {
      return text.find_first_of(u" .([") == std::u16string_view::npos;
    };
    std::u16string_view callee(expression);
    for (std::u16string_view call : {std::u16string_view(u"()"), std::u16string_view(u"(...)")}) {
      if (callee.ends_with(call)) { callee.remove_suffix(call.size()); break; }
    }
    // For an array pattern, V8 names only a variable or a function in one.
    if (callee.size() < expression.size() &&
        (use == IteratorUse::Loop || (use == IteratorUse::Pattern && isIdentifier(callee)))) {
      rewritten.assign(callee);
      rewritten += u" is not a function or its return value is not iterable";
    } else if (number == JSMSG_NOT_ITERABLE) {
      // The engine's text is V8's, but for the loop's variable.
      if (subject == expression) return true;
      rewritten = subject + u" is not iterable";
    } else if (use == IteratorUse::CallSpread) {
      rewritten = subject + u" is not iterable (cannot read property " + value + u")";
    } else if (use == IteratorUse::Loop || subject == u".for" ||
               (use == IteratorUse::Pattern && isIdentifier(expression) && number == JSMSG_PROPERTY_FAIL_EXPR)) {
      rewritten = subject + u" is not iterable";
    } else {
      rewritten = described + u" is not iterable (cannot read property Symbol(Symbol.iterator))";
    }
  }
  JS::RootedString replacement(cx, JS_NewUCStringCopyN(cx, rewritten.data(), rewritten.size()));
  if (!replacement) return false;
  return JS_DefineProperty(cx, target, "message", replacement, 0);
}
bool CreatedHook(JSContext* cx, JS::HandleObject target, JS::HandleObject stack, bool* handled) {
  JS::RootedObject state(cx, State(cx));
  if (!state) return !JS_IsExceptionPending(cx);
  if (cx->generatingError && !creatingReplacement && !JS_IsExceptionPending(cx) &&
      target->is<js::ErrorObject>()) {
    JS::Rooted<js::ErrorObject*> error(cx, &target->as<js::ErrorObject>());
    const auto* report = error->getErrorReport();
    if (error->type() == JSEXN_INTERNALERR && report &&
        report->errorNumber == JSMSG_OVER_RECURSED) {
      return ThrowReplacementError(cx, error, stack, *report, JSEXN_RANGEERR,
                                   "Maximum call stack size exceeded");
    }
    std::string message;
    if (report && !NodeOriginMessage(cx, *error, *report, message)) return false;
    if (!message.empty()) {
      return ThrowReplacementError(cx, error, stack, *report, error->type(), message.c_str());
    }
  }
  *handled = true;
  if (js::IsProxy(target)) {
    return Throw(cx, JSEXN_TYPEERR, nullptr, "Error stack capture does not accept Proxy targets");
  }
  JS::RootedObject map(cx, &JS::GetReservedSlot(state, Cache).toObject());
  if (!NormalizeUndefinedBindingMessage(cx, target, map)) return false;
  if (!NormalizeEngineMessage(cx, target, map)) return false;
  if (!NormalizeNullishPropertyMessage(cx, target, map)) return false;
  if (!NormalizeDestructuringMessage(cx, target, map)) return false;
  if (!NormalizeNonExtensibleMessage(cx, target, map)) return false;
  int32_t limit;
  if (!Limit(cx, state, &limit)) return false;
  JS::RootedObject capture(cx, JS_NewObject(cx, &kCapture));
  if (!capture) return false;
  JS::SetReservedSlot(capture, SavedStack, JS::ObjectOrNullValue(stack));
  JS::SetReservedSlot(capture, CaptureLimit, JS::Int32Value(limit));
  JS::SetReservedSlot(capture, Cached, JS::BooleanValue(limit < 0));
  JS::RootedObject files(cx, CaptureSourceFiles(cx));
  if (!files) return false;
  JS::SetReservedSlot(capture, SourceFiles, JS::ObjectValue(*files));
  JS::RootedObject records(cx, JS::TakeErrorStackCallRecords(cx, stack));
  JS::SetReservedSlot(capture, CallRecords, JS::ObjectOrNullValue(records));
  // Publish after defining the real accessors; a refused re-capture keeps its
  // original trace/cache and exception. WeakMap ephemerons own capture edges.
  if (!JS_DefineProperty(cx, target, "stack", GetStack, SetStack, 0)) return false;
  JS::RootedValue key(cx, JS::ObjectValue(*target)), value(cx, JS::ObjectValue(*capture));
  return JS::SetWeakMapEntry(cx, map, key, value);
}
bool SetPrepare(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  MOZ_RELEASE_ASSERT(args.get(0).isObject() && JS::IsCallable(&args[0].toObject()));
  JS::RootedObject state(cx, State(cx)); if (!state) return false;
  JS::SetReservedSlot(state, PrepareCallback, args[0]); args.rval().setUndefined(); return true;
}
bool SetEnhance(JSContext* cx, unsigned argc, JS::Value* vp) {
  auto args = JS::CallArgsFromVp(argc, vp);
  MOZ_RELEASE_ASSERT(args.get(0).isObject() && JS::IsCallable(&args[0].toObject()));
  MOZ_RELEASE_ASSERT(args.get(1).isObject() && JS::IsCallable(&args[1].toObject()));
  JS::RootedObject state(cx, State(cx)); if (!state) return false;
  JS::SetReservedSlot(state, BeforeFatal, args[0]); JS::SetReservedSlot(state, AfterFatal, args[1]);
  args.rval().setUndefined(); return true;
}

}  // namespace

bool ReadUnformattedErrorStack(JSContext* cx, JS::HandleValue value,
                               JS::MutableHandleObject stack) {
  stack.set(nullptr);
  JS::RootedObject target(cx, Target(cx, value));
  if (!target) return !JS_IsExceptionPending(cx);
  {
    JSAutoRealm realm(cx, target);
    JS::RootedObject state(cx, State(cx));
    if (!state) return !JS_IsExceptionPending(cx);
    JS::RootedObject map(cx, &JS::GetReservedSlot(state, Cache).toObject());
    JS::RootedValue key(cx, JS::ObjectValue(*target)), stored(cx);
    if (!JS::GetWeakMapEntry(cx, map, key, &stored)) return false;
    if (stored.isObject()) {
      JS::RootedObject capture(cx, &stored.toObject());
      if (!JS::GetReservedSlot(capture, Cached).toBoolean())
        stack.set(JS::GetReservedSlot(capture, SavedStack).toObjectOrNull());
    }
  }
  return !stack || JS_WrapObject(cx, stack);
}

JSObject* CreateErrorStackState(JSContext* cx) {
  JS::RootedObject state(cx, JS_NewObject(cx, &kState));
  JS::RootedObject map(cx, JS::NewWeakMapObject(cx)), error(cx);
  if (!state || !map || !JS_GetClassObject(cx, JSProto_Error, &error)) return nullptr;
  JS::SetReservedSlot(state, Cache, JS::ObjectValue(*map));
  JS::SetReservedSlot(state, OriginalError, JS::ObjectValue(*error));
  JS::RootedValue prototype(cx), stringify(cx);
  if (!JS_GetProperty(cx, error, "prototype", &prototype)) return nullptr;
  JS::RootedObject errorPrototype(cx, &prototype.toObject());
  // Node exposes the lazy stack on each captured error. Leaving the engine's
  // prototype accessor lets serialization retain a raw stack when formatting
  // the error's own stack throws.
  JS::ObjectOpResult removedStack;
  if (!JS_DeleteProperty(cx, errorPrototype, "stack", removedStack) ||
      !removedStack.ok()) return nullptr;
  if (!JS_GetProperty(cx, errorPrototype, "toString", &stringify) ||
      !JS_DefineProperty(cx, error, "stackTraceLimit", v8::bridge::InitialStackTraceLimit(),
                         JSPROP_ENUMERATE)) return nullptr;
  JS::SetReservedSlot(state, OriginalToString, stringify);
  JS::RootedObject sitePrototype(cx, JS_NewPlainObject(cx));
  if (!sitePrototype) return nullptr;
  static const JSFunctionSpec methods[] = {
      JS_FN("toString", SiteText, 0, 0), JS_FN("getFileName", SiteFilename, 0, 0),
      JS_FN("getScriptNameOrSourceURL", SiteScriptName, 0, 0),
      JS_FN("getFunctionName", SiteFunctionName, 0, 0),
      JS_FN("getLineNumber", SiteLine, 0, 0), JS_FN("getColumnNumber", SiteColumn, 0, 0),
      JS_FN("getEnclosingLineNumber", SiteEnclosingLine, 0, 0),
      JS_FN("getEnclosingColumnNumber", SiteEnclosingColumn, 0, 0),
      JS_FN("getThis", SiteThis, 0, 0), JS_FN("getFunction", SiteFunction, 0, 0),
      JS_FN("getTypeName", SiteTypeName, 0, 0), JS_FN("getMethodName", SiteMethodName, 0, 0),
      JS_FN("getEvalOrigin", SiteEvalOrigin, 0, 0), JS_FN("isToplevel", SiteIsToplevel, 0, 0),
      JS_FN("isEval", SiteIsEval, 0, 0), JS_FN("isNative", SiteIsNative, 0, 0),
      JS_FN("isConstructor", SiteIsConstructor, 0, 0), JS_FN("isAsync", SiteIsAsync, 0, 0),
      JS_FN("isPromiseAll", SiteIsPromiseAll, 0, 0), JS_FN("getPromiseIndex", SitePromiseIndex, 0, 0),
      JS_FS_END};
  if (!JS_DefineFunctions(cx, sitePrototype, methods)) return nullptr;
  JS::SetReservedSlot(state, SitePrototype, JS::ObjectValue(*sitePrototype));
  JS::SetEmbeddingErrorStackHooks(JS_GetRuntime(cx), LimitHook, CreatedHook);
  return state;
}

}  // namespace kandelo::node
