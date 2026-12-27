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
// A source and the start offset of one function in it. Functions in one
// source share its origin but have their own enclosing position.
using NativeSourceKey=std::pair<uintptr_t,uint32_t>;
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
namespace {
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
    const NativeSourceKey key{reinterpret_cast<uintptr_t>(source),extent.toStringStart};
    auto* function=script->function();
    const bool explicitConstructor=function&&function->isClassConstructor()&&
        extent.sourceStart>extent.toStringStart;
    auto found=registry.records.find(key);
    NativeSourceRecord* record;
    if(found!=registry.records.end())record=found->second;
    else {
      auto [position,inserted]=registry.records.emplace(key,nullptr);CHECK(inserted);
      try {
        record=new NativeSourceRecord(state->sourceRegistry,source,key,
            ReadNativeSourceOrigin(script));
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
