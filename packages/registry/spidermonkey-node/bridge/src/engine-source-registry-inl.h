#ifndef KANDELO_NODE_ENGINE_SOURCE_REGISTRY_INL_H
#define KANDELO_NODE_ENGINE_SOURCE_REGISTRY_INL_H

#include "vm/SavedFrame.h"
#include "vm/JSScript.h"

namespace v8 {
// A caller's signed compilation origin. Positions stay wide until they leave
// through the V8 API; see MapNativeSourcePosition.
struct NativeSourcePosition {
  int64_t line;
  int64_t column;
};
struct NativeSourceOrigin {
  int64_t lineOffset;
  int64_t columnOffset;
  bool functionBody = false;
};
namespace {
NativeSourceOrigin ReadNativeSourceOrigin(JSScript* script);
}
struct NativeSourceRecord;
// A source, the start offset of one function in it, and whether that is a
// function: top-level code can start where its first function does. Functions
// in one source share its origin but have their own enclosing position.
using NativeSourceKey=std::tuple<uintptr_t,uint32_t,bool>;
struct NativeSourceRegistry {
  // Non-owning native identities. Each record erases its key before releasing
  // its source; a record's immutable source reference prevents address reuse.
  std::map<NativeSourceKey,NativeSourceRecord*> records;
  ~NativeSourceRegistry(){CHECK(records.empty());}
};
struct NativeSourceRecord final:js::NativeFrameMetadata {
  uint32_t references=0;
  std::shared_ptr<NativeSourceRegistry> registry;
  RefPtr<js::ScriptSource> source;
  const NativeSourceKey key;
  const NativeSourceOrigin origin;
  // Code that eval or a Function constructor compiled has V8's description of
  // the place that compiled it (CallSite.getEvalOrigin).
  mozilla::Maybe<std::u16string> evalOrigin;
  // The function a Function constructor returned. V8 leaves it unnamed; the
  // engine names it "anonymous".
  bool constructedFunction=false;
  bool strict=false;
  // The engine guessed this function's name from its surroundings.
  bool guessedName=false;
  // For an explicit class constructor, where its parameter list starts.
  mozilla::Maybe<uint32_t> constructorParameters;
  // Computed on first use and shared by every frame of this function.
  mozilla::Maybe<NativeSourcePosition> enclosingPosition;
  NativeSourceRecord(std::shared_ptr<NativeSourceRegistry> owner,
      js::ScriptSource* input,NativeSourceKey sourceKey,NativeSourceOrigin sourceOrigin)
      :registry(std::move(owner)),source(input),key(sourceKey),origin(sourceOrigin){}
  void AddRef() override {CHECK_NE(references,UINT32_MAX);++references;}
  void Release() override {CHECK(references);if(!--references)delete this;}
  ~NativeSourceRecord() override {CHECK_EQ(registry->records.erase(key),size_t(1));}
};
}
#include "kandelo-node/native-source-location.h"
namespace v8 {
namespace {
// Whether eval compiled a source, or a constructor of functions did. V8
// reports both as eval code.
bool IsConstructedFunctionSource(const js::ScriptSource* source){
  if(!source->hasIntroductionType())return false;
  const std::string_view type(source->introductionType());
  return type=="Function"||type=="AsyncFunction"||type=="GeneratorFunction"||type=="AsyncGenerator";
}
bool IsEvalSource(const js::ScriptSource* source){
  return IsConstructedFunctionSource(source)||
      (source->hasIntroductionType()&&std::string_view(source->introductionType())=="eval");
}
// V8's description of where eval code came from: its own sourceURL, or
// "eval at caller (file.js:3:1)", where the caller can be eval code itself:
// "eval at <anonymous> (eval at caller (file.js:3:1))".
bool DescribeEvalOrigin(JSContext* cx,js::BaseScript* script,std::u16string* text){
  size_t open=0;
  for(;;){
    auto* source=script->scriptSource();
    if(source->hasDisplayURL()){text->append(source->displayURL());break;}
    text->append(u"eval at ");
    auto* caller=script->sourceObject()->unwrappedIntroductionScript();
    std::u16string name;
    if(auto* function=caller?caller->function():nullptr){
      if(auto* atom=function->maybePartialDisplayAtom()){
        name.resize(atom->length());js::CopyChars(name.data(),*atom);
        if(function->hasGuessedAtom())name=kandelo::node::NativeGuessedFunctionName(name);
      }
    }
    text->append(name.empty()?u"<anonymous>":name);
    if(!caller)break;
    text->append(u" (");++open;
    auto* callerSource=caller->scriptSource();
    if(IsEvalSource(callerSource)){script=caller;continue;}
    const char* filename=callerSource->filename();
    if(!filename){text->append(u"unknown source");break;}
    size_t length;
    JS::UniqueTwoByteChars file(JS::UTF8CharsToNewTwoByteCharsZ(cx,
        JS::UTF8Chars(filename,std::strlen(filename)),&length,js::MallocArena).get());
    if(!file)return false;
    text->append(file.get(),length);
    if(caller->hasBytecode()&&source->hasIntroductionOffset()&&
       source->introductionOffset()<caller->asJSScript()->length()){
      auto* code=caller->asJSScript();JS::LimitedColumnNumberOneOrigin column;
      const uint32_t line=js::PCToLineNumber(code,code->offsetToPC(source->introductionOffset()),&column);
      // V8 counts this position from the start of the caller's text, without
      // the offsets its compilation asked for.
      auto origin=ReadNativeSourceOrigin(code);origin.lineOffset=origin.columnOffset=0;
      const auto position=kandelo::node::MapNativeSourcePosition(line,column.oneOriginValue(),
          callerSource->startLine(),callerSource->startColumn().oneOriginValue(),origin);
      for(int64_t coordinate:{position.line,position.column})
        for(char c:":"+std::to_string(coordinate))text->push_back(char16_t(c));
    }
    break;
  }
  text->append(open,u')');return true;
}
bool CaptureNativeFrameMetadata(JSContext* cx,JSScript* script,
                                js::NativeFrameMetadata** output){
  *output=nullptr;
  auto state=ReadNativeEngineState(cx);if(!state)return false;
  try {
    if(!state->sourceRegistry)state->sourceRegistry=std::make_shared<NativeSourceRegistry>();
    auto& registry=*state->sourceRegistry;
    auto* source=script->scriptSource();
    // A function is keyed by where its source text starts. For a class
    // constructor that is the class, which V8 reports for a synthesized
    // constructor. V8 places an explicit constructor at its `constructor`
    // member, which ReadNativeEnclosingPosition finds before the parameter
    // list. The parser records the list's `(` as sourceStart, after the
    // class start; a synthesized constructor's sourceStart is the class.
    const auto extent=script->extent();
    auto* function=script->function();
    const NativeSourceKey key{reinterpret_cast<uintptr_t>(source),extent.toStringStart,function!=nullptr};
    const bool explicitConstructor=function&&function->isClassConstructor()&&
        extent.sourceStart>extent.toStringStart;
    auto found=registry.records.find(key);
    NativeSourceRecord* record;
    if(found!=registry.records.end())record=found->second;
    else {
      const bool constructed=IsConstructedFunctionSource(source);
      auto origin=ReadNativeSourceOrigin(script);
      // V8 compiles a constructed function's text in parentheses.
      if(constructed)++origin.columnOffset;
      mozilla::Maybe<std::u16string> evalOrigin;
      if(IsEvalSource(source)){
        evalOrigin.emplace();
        if(!DescribeEvalOrigin(cx,script,evalOrigin.ptr()))return false;
      }
      auto [position,inserted]=registry.records.emplace(key,nullptr);CHECK(inserted);
      try {
        record=new NativeSourceRecord(state->sourceRegistry,source,key,
            origin);
        record->evalOrigin=std::move(evalOrigin);
        record->constructedFunction=constructed&&function&&extent.toStringStart==0;
        record->strict=script->strict();
        record->guessedName=function&&function->hasGuessedAtom();
        if(explicitConstructor)record->constructorParameters.emplace(extent.sourceStart);
        position->second=record;
      }catch(...){registry.records.erase(position);throw;}
    }
    record->AddRef();*output=record;return true;
  }catch(const std::bad_alloc&){JS_ReportOutOfMemory(cx);return false;}
}
}
}
namespace kandelo::node {
inline v8::NativeSourceRecord* NativeFrameSourceRecord(js::SavedFrame& frame){
  return static_cast<v8::NativeSourceRecord*>(frame.getNativeFrameMetadata());
}
inline js::ScriptSource* NativeFrameSource(js::SavedFrame& frame){
  auto* record=NativeFrameSourceRecord(frame);return record?record->source.get():nullptr;
}
}
#endif
