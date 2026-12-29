#ifndef KANDELO_ENGINE_MEMORY_SERVICES_INL_H
#define KANDELO_ENGINE_MEMORY_SERVICES_INL_H

// Included inside namespace v8 after the actual NativeIsolateData definition.
// Node keeps its observers, worker termination and snapshot/profile decisions.
// This adapter owns only engine callbacks and the real existing GC-cell cap.
struct NativeMemoryServices {
  static NativeIsolateData& Data(Isolate* isolate){
    CHECK(isolate&&isolate->native_);auto& data=*isolate->native_;
    data.AssertForeground();CHECK(data.cx&&data.cx==js::TlsContext.get());return data;
  }
  struct Depth {
    unsigned& value;
    explicit Depth(unsigned& input):value(input){++value;}
    ~Depth(){CHECK(value);--value;}
  };
  static void SetCellLimit(NativeIsolateData& data,size_t bytes){
    CHECK(bytes&&bytes<=size_t(UINT32_MAX));
    CHECK(data.cx->runtime()->gc.setParameter(data.cx,JSGC_MAX_BYTES,uint32_t(bytes)));
  }
  static size_t UsedManagedBytes(Isolate* isolate){
    HeapStatistics statistics;isolate->GetHeapStatistics(&statistics);
    return statistics.used_heap_size();
  }
  static void RestoreCellLimit(Isolate* isolate,size_t requested){
    auto& data=Data(isolate);const size_t used=UsedManagedBytes(isolate);
    const size_t slack=used/4;
    const size_t minimum=slack>SIZE_MAX-used?SIZE_MAX:used+slack;
    const size_t current=JS_GetGCParameter(data.cx,JSGC_MAX_BYTES);
    SetCellLimit(data,std::min(current,std::max(requested,minimum)));
  }
  static GCCallbackFlags Flags(NativeIsolateData& data,JS::GCReason reason){
    int flags=int(data.explicitGcFlags);
    if(reason==JS::GCReason::LAST_DITCH)
      flags|=kGCCallbackFlagLastResort|kGCCallbackFlagCollectAllAvailableGarbage;
    if(reason==JS::GCReason::MEM_PRESSURE)
      flags|=kGCCallbackFlagCollectAllAvailableGarbage|kGCCallbackFlagCollectAllExternalMemory;
    return GCCallbackFlags(flags);
  }
  static void Notify(Isolate* isolate,bool begin,GCType type,GCCallbackFlags flags){
    auto& data=Data(isolate);if(data.gcCallbackDepth)return;
    CHECK(data.state&&!JS::RuntimeHeapIsBusy());Depth depth(data.gcCallbackDepth);
    PreserveNativeFailure failure(data.cx);NativeCallbackEntry callback(*data.state);
    Isolate::DisallowJavascriptExecutionScope noJavascript(isolate,Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
    try {
      // Registrations made during a callback apply to later collections.
      // Shared records let removals suppress an as-yet-uninvoked callback
      // without invalidating the current native iteration or borrowing data.
      const auto snapshot=begin?data.gcPrologues:data.gcEpilogues;
      for(const auto& record:snapshot){
        if(!record->active||!(int(record->filter)&int(type)))continue;
        if(record->callbackWithData)record->callbackWithData(isolate,type,flags,record->data);
        else record->callback(isolate,type,flags);
      }
      if(!begin&&type==kGCTypeMarkSweepCompact&&data.restoreCellHeapThreshold>0){
        const size_t used=UsedManagedBytes(isolate);
        if(double(used)<double(data.initialCellHeapLimit)*data.restoreCellHeapThreshold)
          RestoreCellLimit(isolate,data.initialCellHeapLimit);
      }
    }catch(const std::bad_alloc&){bridge::FatalOutOfMemory(isolate,"Native GC callback dispatch",false);}
  }
  // V8 writes two trace events for each collection: a begin and end pair for
  // DevTools, which reports the heap's size, and one timed event. Tools find
  // them by V8's names. `type` says why the collection ran, so it is the
  // engine's own reason, not a V8 one.
  static void TraceTimeline(JSContext* cx, bool begin, bool minor,
                            const char* reason) {
    auto* platform = V8::GetCurrentPlatform();
    if (!platform) return;
    auto* controller = platform->GetTracingController();
    // The controller keeps one flag per category for the whole process, which
    // V8's own trace macros also look up once.
    static const uint8_t* const enabled =
        controller->GetCategoryGroupEnabled("devtools.timeline,v8");
    if (!*enabled) return;
    // TRACE_VALUE_TYPE_UINT and TRACE_VALUE_TYPE_STRING.
    const uint8_t types[] = {2, 6};
    const char* names[] = {begin ? "usedHeapSizeBefore" : "usedHeapSizeAfter",
                           "type"};
    // The space that holds cells: tenured arenas, and the nursery until it is
    // emptied. The collector keeps these totals. UsedManagedBytes counts live
    // bytes, but it collects garbage first, so it cannot measure a collection.
    const auto& nursery = cx->runtime()->gc.nursery();
    const uint64_t used = uint64_t(JS_GetGCParameter(cx, JSGC_BYTES)) +
                          (nursery.isEmpty() ? 0 : nursery.totalCommitted());
    const uint64_t values[] = {used,
                               uint64_t(reinterpret_cast<uintptr_t>(reason))};
    controller->AddTraceEvent(begin ? 'B' : 'E', enabled,
                              minor ? "MinorGC" : "MajorGC", nullptr, 0, 0,
                              reason ? 2 : 1, names, types, values, nullptr, 0);
  }
  static void TraceDuration(NativeIsolateData& data, bool begin, bool minor) {
    auto* platform = V8::GetCurrentPlatform();
    if (!platform) return;
    auto* controller = platform->GetTracingController();
    static const uint8_t* const enabled =
        controller->GetCategoryGroupEnabled("v8");
    const char* name = minor ? "V8.GCScavenger" : "V8.GCCompactor";
    uint64_t& event = minor ? data.minorGcTrace : data.majorGcTrace;
    if (begin) {
      if (*enabled)
        event = controller->AddTraceEvent('X', enabled, name, nullptr, 0, 0, 0,
                                          nullptr, nullptr, nullptr, nullptr, 0);
    } else if (const uint64_t started = std::exchange(event, 0)) {
      controller->UpdateTraceEventDuration(enabled, name, started);
    }
  }
  // As in V8, the callbacks run between the two events' boundaries, so a
  // collection that a callback starts cannot overwrite the timed event.
  static void Observe(Isolate* isolate, bool begin, GCType type,
                      GCCallbackFlags flags, const char* reason) {
    auto& data = Data(isolate);
    const bool minor = type == kGCTypeScavenge;
    if (begin) {
      TraceTimeline(data.cx, true, minor, reason);
    } else {
      TraceDuration(data, false, minor);
    }
    Notify(isolate, begin, type, flags);
    if (begin) {
      TraceDuration(data, true, minor);
    } else {
      TraceTimeline(data.cx, false, minor, nullptr);
    }
  }
  static void Major(JSContext* cx,JSGCStatus status,JS::GCReason reason,void* raw){
    auto* isolate=static_cast<Isolate*>(raw);auto& data=Data(isolate);CHECK(data.cx==cx);
    Observe(isolate,status==JSGC_BEGIN,kGCTypeMarkSweepCompact,Flags(data,reason),JS::ExplainGCReason(reason));
    if(status==JSGC_END){
      // Growth is measured from what a full collection left. Set that first,
      // so the reconciliation below cannot ask for another collection. One of
      // a few zones need not have reached the owners of external memory.
      if(cx->runtime()->gc.isFullGc())
        data.state->externalLowSinceGc=size_t(std::min(
            data.state->nativeExternalCredits.load(),uint64_t(SIZE_MAX)));
      SyncNativeExternalPressure(*data.state);OnNativeMemoryGC(*data.state);
    }
  }
  static void Minor(JSContext* cx,bool begin,void* raw){
    auto* isolate=static_cast<Isolate*>(raw);auto& data=Data(isolate);CHECK(data.cx==cx);
    // A nursery collection that nothing asked for by name, such as the one
    // that starts a full collection, reports no reason.
    const auto& nursery=cx->runtime()->gc.nursery();
    const char* reason=begin&&nursery.minorGCRequested()?JS::ExplainGCReason(nursery.minorGCTriggerReason()):nullptr;
    Observe(isolate,begin,kGCTypeScavenge,data.explicitGcFlags,reason);
    if(!begin)SyncNativeExternalPressure(*data.state);
  }
  static bool NearLimit(JSContext* cx,void* raw){
    auto* isolate=static_cast<Isolate*>(raw);auto& data=Data(isolate);CHECK(data.cx==cx);
    CHECK(data.state&&!JS::RuntimeHeapIsBusy());
    PreserveNativeFailure failure(cx);NativeCallbackEntry callback(*data.state);
    Isolate::DisallowJavascriptExecutionScope noJavascript(isolate,Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
    // V8 collects all available garbage before every heap-limit failure and
    // consults near-heap-limit callbacks only if the heap is still full.
    // SpiderMonkey's own last-ditch GC runs at most once a minute
    // (JSGC_MIN_LAST_DITCH_GC_PERIOD), and its per-zone triggers never fire
    // for many small vm-context zones, so a capped heap that fills twice
    // within a minute would fail with collectable garbage. Native records
    // are drained at the next native safe point; their storage is not cells.
    JS::PrepareForFullGC(cx);JS::NonIncrementalGC(cx,JS::GCOptions::Shrink,JS::GCReason::LAST_DITCH);
    if(JS_GetGCParameter(cx,JSGC_BYTES)<JS_GetGCParameter(cx,JSGC_MAX_BYTES))return true;
    if(data.nearHeapCallbacks.empty())return false;
    const auto entry=data.nearHeapCallbacks.back();
    const size_t requested=entry.first(entry.second,JS_GetGCParameter(cx,JSGC_MAX_BYTES),data.initialCellHeapLimit);
    const size_t current=JS_GetGCParameter(cx,JSGC_MAX_BYTES);
    if(requested>current){SetCellLimit(data,requested);return true;}
    // A callback may collect instead of extending the cap. Retry the actual
    // allocation if that collection brought usage below the existing cap.
    return JS_GetGCParameter(cx,JSGC_BYTES)<current;
  }
  static void Collect(Isolate* isolate,GCCallbackFlags flags,
                      JS::GCOptions options,JS::GCReason reason){
    auto& data=Data(isolate);CHECK(data.state&&!JS::RuntimeHeapIsBusy());
    PreserveNativeFailure failure(data.cx);NativeCallbackEntry callback(*data.state);
    Isolate::DisallowJavascriptExecutionScope noJavascript(isolate,Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
    const auto prior=data.explicitGcFlags;
    auto restore=mozilla::MakeScopeExit([&]{data.explicitGcFlags=prior;});
    data.explicitGcFlags=flags;
    JS::PrepareForFullGC(data.cx);JS::NonIncrementalGC(data.cx,options,reason);
    if(data.state->cppHeap)data.state->cppHeap->DrainRetired();
  }
  // V8 collects all available garbage before it reports that a buffer does not
  // fit. The engine asks its embedding to do that for large allocations. The
  // request comes from inside an allocation, so retired native records wait
  // for the next safe point, as they do after NearLimit.
  static void CollectForLargeAllocation(Isolate* isolate){
    auto& data=Data(isolate);
    if(!data.memoryServicesInstalled||data.gcCallbackDepth||JS::RuntimeHeapIsBusy())return;
    PreserveNativeFailure failure(data.cx);NativeCallbackEntry callback(*data.state);
    Isolate::DisallowJavascriptExecutionScope noJavascript(isolate,Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
    JS::PrepareForFullGC(data.cx);JS::NonIncrementalGC(data.cx,JS::GCOptions::Shrink,JS::GCReason::MEM_PRESSURE);
  }
  static void LowMemory(Isolate* isolate){
    Collect(isolate,GCCallbackFlags(kGCCallbackFlagCollectAllAvailableGarbage|kGCCallbackFlagCollectAllExternalMemory),
            JS::GCOptions::Shrink,JS::GCReason::MEM_PRESSURE);
  }
  static void CollectForTesting(Isolate* isolate){
    Collect(isolate,kGCCallbackFlagForced,JS::GCOptions::Normal,JS::GCReason::API);
  }
  // V8's last-resort testing collection reports only that it collects all
  // available garbage. Shrinking also releases empty chunks, as V8 does.
  static void CollectAllAvailableForTesting(Isolate* isolate){
    Collect(isolate,kGCCallbackFlagCollectAllAvailableGarbage,JS::GCOptions::Shrink,JS::GCReason::API);
  }
  // A forced nursery collection is SpiderMonkey's young-generation scavenge.
  // It runs whether or not the nursery wants one, like V8's minor test GC.
  static void CollectNurseryForTesting(Isolate* isolate){
    auto& data=Data(isolate);CHECK(data.state&&!JS::RuntimeHeapIsBusy());
    PreserveNativeFailure failure(data.cx);NativeCallbackEntry callback(*data.state);
    Isolate::DisallowJavascriptExecutionScope noJavascript(isolate,Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
    const auto prior=data.explicitGcFlags;
    auto restore=mozilla::MakeScopeExit([&]{data.explicitGcFlags=prior;});
    data.explicitGcFlags=kGCCallbackFlagForced;
    data.cx->runtime()->gc.minorGC(JS::GCReason::API);
  }
  static void Initialize(Isolate* isolate){
    auto& data=Data(isolate);CHECK(!data.memoryServicesInstalled);
    data.initialCellHeapLimit=JS_GetGCParameter(data.cx,JSGC_MAX_BYTES);
    // This is the canonical owner of this newly-created context's GC hooks.
    // Native clients register with these lists instead of replacing the hook.
    JS_SetGCCallback(data.cx,Major,isolate);
    JS::SetNativeMinorGCObserver(data.cx,Minor,isolate);
    JS::SetNativeCellHeapLimitCallback(data.cx,NearLimit,isolate);
    data.memoryServicesInstalled=true;
  }
  static void Retire(Isolate* isolate){
    auto& data=Data(isolate);if(!data.memoryServicesInstalled)return;
    CHECK(!data.gcCallbackDepth&&!data.cx->nativeCellHeapLimitRunning);
    JS_SetGCCallback(data.cx,nullptr,nullptr);
    JS::SetNativeMinorGCObserver(data.cx,nullptr,nullptr);
    JS::SetNativeCellHeapLimitCallback(data.cx,nullptr,nullptr);
    for(auto* list:{&data.gcPrologues,&data.gcEpilogues})
      for(const auto& record:*list)record->active=false;
    data.gcPrologues.clear();data.gcEpilogues.clear();data.nearHeapCallbacks.clear();
    data.memoryServicesInstalled=false;
  }
  static void Add(Isolate* isolate,bool begin,Isolate::GCCallback callback,
      Isolate::GCCallbackWithData withData,void* raw,GCType filter){
    auto& data=Data(isolate);CHECK(data.memoryServicesInstalled&&(callback||withData));
    CHECK(!(int(filter)&~int(kGCTypeAll)));auto& list=begin?data.gcPrologues:data.gcEpilogues;
    for(const auto& row:list)CHECK(row->callback!=callback||row->callbackWithData!=withData||row->data!=raw);
    try {
      auto row=std::make_shared<NativeGcCallbackRecord>();row->callback=callback;
      row->callbackWithData=withData;row->data=raw;row->filter=filter;list.push_back(std::move(row));
    }catch(const std::bad_alloc&){bridge::FatalOutOfMemory(isolate,"Native GC callback registration",false);}
  }
  static void Remove(Isolate* isolate,bool begin,Isolate::GCCallback callback,
      Isolate::GCCallbackWithData withData,void* raw){
    auto& data=Data(isolate);auto& list=begin?data.gcPrologues:data.gcEpilogues;
    auto row=std::find_if(list.begin(),list.end(),[&](const auto& item){return item->callback==callback&&item->callbackWithData==withData&&item->data==raw;});
    CHECK(row!=list.end());(*row)->active=false;list.erase(row);
  }
};
void bridge::CollectForLargeAllocation(){
  // Threads with no Isolate, such as the engine's helpers, collect nothing.
  if(auto* isolate=Isolate::TryGetCurrent())NativeMemoryServices::CollectForLargeAllocation(isolate);
}
bool bridge::CollectForSharedBuffer(JSContext* cx,size_t bytes){
  // The same steps and threshold as JSRuntime::onOutOfMemoryCanGC, which the
  // engine uses for an ArrayBuffer but not for a shared one.
  if(bytes<JSRuntime::LARGE_ALLOCATION||JS::RuntimeHeapIsBusy())return false;
  CollectForLargeAllocation();
  // Dropped buffers may still be waiting for the background sweeper.
  cx->runtime()->gc.onOutOfMallocMemory();
  return true;
}
void Isolate::AddGCPrologueCallback(GCCallback callback,GCType filter){NativeMemoryServices::Add(this,true,callback,nullptr,nullptr,filter);}
void Isolate::AddGCPrologueCallback(GCCallbackWithData callback,void* data,GCType filter){NativeMemoryServices::Add(this,true,nullptr,callback,data,filter);}
void Isolate::AddGCEpilogueCallback(GCCallback callback,GCType filter){NativeMemoryServices::Add(this,false,callback,nullptr,nullptr,filter);}
void Isolate::AddGCEpilogueCallback(GCCallbackWithData callback,void* data,GCType filter){NativeMemoryServices::Add(this,false,nullptr,callback,data,filter);}
void Isolate::RemoveGCPrologueCallback(GCCallback callback){NativeMemoryServices::Remove(this,true,callback,nullptr,nullptr);}
void Isolate::RemoveGCPrologueCallback(GCCallbackWithData callback,void* data){NativeMemoryServices::Remove(this,true,nullptr,callback,data);}
void Isolate::RemoveGCEpilogueCallback(GCCallback callback){NativeMemoryServices::Remove(this,false,callback,nullptr,nullptr);}
void Isolate::RemoveGCEpilogueCallback(GCCallbackWithData callback,void* data){NativeMemoryServices::Remove(this,false,nullptr,callback,data);}
void Isolate::AddNearHeapLimitCallback(NearHeapLimitCallback callback,void* raw){
  auto& data=NativeMemoryServices::Data(this);CHECK(data.memoryServicesInstalled&&callback);
  CHECK_LT(data.nearHeapCallbacks.size(),size_t(100));
  for(const auto& row:data.nearHeapCallbacks)CHECK(row.first!=callback);
  try {data.nearHeapCallbacks.emplace_back(callback,raw);}
  catch(const std::bad_alloc&){bridge::FatalOutOfMemory(this,"Native heap-limit callback registration",false);}
}
void Isolate::RemoveNearHeapLimitCallback(NearHeapLimitCallback callback,size_t requested){
  auto& data=NativeMemoryServices::Data(this);
  auto row=std::find_if(data.nearHeapCallbacks.begin(),data.nearHeapCallbacks.end(),[&](const auto& item){return item.first==callback;});
  CHECK(row!=data.nearHeapCallbacks.end());data.nearHeapCallbacks.erase(row);
  if(requested)NativeMemoryServices::RestoreCellLimit(this,requested);
}
void Isolate::AutomaticallyRestoreInitialHeapLimit(double threshold){
  auto& data=NativeMemoryServices::Data(this);CHECK(std::isfinite(threshold)&&threshold>=0&&threshold<=1);
  data.restoreCellHeapThreshold=threshold;
}
#endif
