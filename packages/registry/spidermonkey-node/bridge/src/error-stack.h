#ifndef KANDELO_NODE_ERROR_STACK_H
#define KANDELO_NODE_ERROR_STACK_H

#include "js/TypeDecls.h"

namespace v8 {
class Isolate;
namespace bridge {
// Handle conversion and dispatch from SpiderMonkey's pending error state
// into the existing Node-facing message and stack callbacks.
struct NativeExceptionServices {
  static bool ReportNativeException(Isolate*,JS::HandleValue,JS::HandleObject);
  static void MaybeAbortOnUncaught(Isolate*,JS::HandleValue,JS::HandleObject);
  static void ApplyUncaughtStackCapture(Isolate*,JS::Realm*);
  static bool PrepareNativeStack(JSContext*,JS::HandleValue,JS::HandleObject,bool*,JS::MutableHandleValue);
};
}  // namespace bridge
}  // namespace v8

namespace kandelo::node {
// Install before original primordials snapshot the realm's Error intrinsics.
JSObject* CreateErrorStackState(JSContext* cx);
JSObject* GetErrorStackBinding(JSContext* cx);
// Reading a message can use the pending structured capture without formatting it.
bool ReadUnformattedErrorStack(JSContext* cx, JS::HandleValue value,
                               JS::MutableHandleObject stack);
enum class ErrorStackCallback { Prepare, BeforeFatal, AfterFatal };
bool GetCurrentErrorStackCallback(JSContext*,JS::HandleObject,ErrorStackCallback,JS::MutableHandleValue);
bool SetCurrentErrorStackCallback(JSContext*,JS::HandleObject,ErrorStackCallback,JS::HandleValue);
bool EnhanceFatalExceptionStack(JSContext* cx, JS::HandleValue error,
                               bool afterInspector, JS::MutableHandleValue out);
}  // namespace kandelo::node

#endif
