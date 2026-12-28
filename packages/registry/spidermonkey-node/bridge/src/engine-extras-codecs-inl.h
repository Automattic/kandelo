#ifndef KANDELO_ENGINE_EXTRAS_CODECS_INL_H
#define KANDELO_ENGINE_EXTRAS_CODECS_INL_H
namespace v8 {
namespace {
// The --expose-gc gc() function follows V8's gc extension
// (deps/v8/src/extensions/gc-extension.cc), the contract Node's tests and
// test/common/gc.js call. gc() is a full synchronous collection. An options
// bag selects the type ('minor', 'major' or 'major-snapshot'), the execution
// ('sync', or 'async': return a promise that a later foreground task resolves
// after collecting) and the flavor ('regular' or 'last-resort'). Any other
// argument, or a bag naming no known option, asks for a synchronous minor
// collection. SpiderMonkey's forced nursery collection and full collection
// are the same operations as V8's scavenge and mark-compact.
enum class NativeGcType {Minor,Major,MajorWithSnapshot};
struct NativeGcRequest {
  NativeGcType type=NativeGcType::Major;
  bool async=false,lastResort=false;
  std::string filename="heap.heapsnapshot";
};
// Reads one string-valued option. A non-string value is ignored, as in V8.
// Returns false with the getter's exception pending.
bool ReadNativeGcOption(JSContext* cx,JS::HandleObject bag,const char* key,std::optional<std::string>* out){
  JS::RootedValue value(cx);if(!JS_GetProperty(cx,bag,key,&value))return false;
  if(!value.isString())return true;
  JS::RootedString text(cx,value.toString());JS::UniqueChars bytes=JS_EncodeStringToUTF8(cx,text);
  if(!bytes)return false;
  try{out->emplace(bytes.get());}catch(const std::bad_alloc&){JS_ReportOutOfMemory(cx);return false;}
  return true;
}
bool ParseNativeGcRequest(JSContext* cx,JS::HandleValue argument,NativeGcRequest* request){
  bool found=false;
  if(argument.isObject()){
    JS::RootedObject bag(cx,&argument.toObject());std::optional<std::string> type,execution,flavor,filename;
    if(!ReadNativeGcOption(cx,bag,"type",&type))return false;
    if(type=="minor"){found=true;request->type=NativeGcType::Minor;}
    else if(type=="major"){found=true;request->type=NativeGcType::Major;}
    else if(type=="major-snapshot"){found=true;request->type=NativeGcType::MajorWithSnapshot;}
    if(!ReadNativeGcOption(cx,bag,"execution",&execution))return false;
    if(execution=="async"){found=true;request->async=true;}
    else if(execution=="sync"){found=true;request->async=false;}
    if(!ReadNativeGcOption(cx,bag,"flavor",&flavor))return false;
    if(flavor=="regular"){found=true;request->lastResort=false;}
    else if(flavor=="last-resort"){found=true;request->lastResort=true;}
    if(request->type==NativeGcType::MajorWithSnapshot){
      if(!ReadNativeGcOption(cx,bag,"filename",&filename))return false;
      if(filename)request->filename=std::move(*filename);
    }
  }
  if(!found)*request=NativeGcRequest{NativeGcType::Minor};
  return true;
}
struct NativeGcSnapshotFile final:OutputStream {
  std::FILE* file;int error=0;
  explicit NativeGcSnapshotFile(std::FILE* output):file(output){}
  int GetChunkSize()override{return 64*1024;}
  WriteResult WriteAsciiChunk(char* data,int size)override{
    if(std::fwrite(data,1,size_t(size),file)==size_t(size))return kContinue;
    error=errno?errno:EIO;return kAbort;
  }
  void EndOfStream()override{}
};
// V8 writes the snapshot with numeric values and internals exposed. A file
// that cannot be written is reported as an error instead of a silent no-op.
bool WriteNativeGcSnapshot(Isolate* isolate,const std::string& filename){
  JSContext* cx=Current(isolate).cx;
  std::FILE* file=std::fopen(filename.c_str(),"w");
  if(!file){
    JS_ReportErrorUTF8(cx,"gc(): cannot open heap snapshot file '%s': %s",filename.c_str(),std::strerror(errno));
    return false;
  }
  HeapProfiler::HeapSnapshotOptions options;
  options.numerics_mode=HeapProfiler::NumericsMode::kExposeNumericValues;
  options.snapshot_mode=HeapProfiler::HeapSnapshotMode::kExposeInternals;
  const HeapSnapshot* snapshot=isolate->GetHeapProfiler()->TakeHeapSnapshot(options);
  // A null snapshot means termination or a pending exception already.
  int failure=0;
  if(snapshot){
    NativeGcSnapshotFile stream(file);snapshot->Serialize(&stream,HeapSnapshot::kJSON);
    failure=stream.error;
    const_cast<HeapSnapshot*>(snapshot)->Delete();
  }
  if(std::fclose(file)!=0&&!failure)failure=errno?errno:EIO;
  if(!snapshot)return false;
  if(failure){
    JS_ReportErrorUTF8(cx,"gc(): cannot write heap snapshot file '%s': %s",filename.c_str(),std::strerror(failure));
    return false;
  }
  return true;
}
bool RunNativeGcRequest(Isolate* isolate,const NativeGcRequest& request){
  switch(request.type){
    case NativeGcType::Minor:NativeMemoryServices::CollectNurseryForTesting(isolate);return true;
    case NativeGcType::Major:
      if(request.lastResort)NativeMemoryServices::CollectAllAvailableForTesting(isolate);
      else NativeMemoryServices::CollectForTesting(isolate);
      return true;
    case NativeGcType::MajorWithSnapshot:
      NativeMemoryServices::CollectForTesting(isolate);return WriteNativeGcSnapshot(isolate,request.filename);
  }
  CHECK(false);return false;
}
}
// Pending gc({execution:'async'}) requests, in posting order. Each posted task
// runs the oldest request. Retirement drops unrun requests without settling
// their promises, as V8 cancels its tasks when the isolate is torn down.
struct NativeAsyncCollections:std::enable_shared_from_this<NativeAsyncCollections> {
  struct Request {NativeGcRequest gc;Global<Promise::Resolver> resolver;};
  std::weak_ptr<State> owner;
  std::shared_ptr<TaskRunner> runner;
  std::list<Request> pending;
  bool closed=false;
  explicit NativeAsyncCollections(const std::shared_ptr<State>& state):owner(state),
      runner(V8::GetCurrentPlatform()->GetForegroundTaskRunner(&state->isolate)){
    CHECK(runner&&runner->NonNestableTasksEnabled());
  }
  struct Delivery final:Task {
    std::weak_ptr<NativeAsyncCollections> owner;
    explicit Delivery(const std::shared_ptr<NativeAsyncCollections>& input):owner(input){}
    void Run()override{if(auto queue=owner.lock())queue->RunNext();}
  };
  void Post(Request request){
    CHECK(!closed&&runner);pending.push_back(std::move(request));
    runner->PostNonNestableTask(std::make_unique<Delivery>(shared_from_this()));
  }
  void Shutdown(){closed=true;pending.clear();runner.reset();owner.reset();}
  void RunNext(){
    if(closed||pending.empty())return;auto state=owner.lock();CHECK(state);state->AssertForeground();
    auto request=std::move(pending.front());pending.pop_front();
    JSContext* cx=state->cx;Isolate* isolate=&state->isolate;
    if(cx->isNativeExecutionTerminating())return;
    Isolate::Scope isolateScope(isolate);HandleScope handles(isolate);auto& frame=Current(isolate);
    auto resolver=request.resolver.Get(isolate);request.resolver.Reset();
    // Collect and settle in the realm that created the promise, so a snapshot
    // write error is created there. V8 settles with microtasks suppressed;
    // the reactions run at the task's ordinary checkpoint.
    JS::RootedObject promise(cx,UnwrapObject(cx,Input(resolver)));CHECK(promise);
    JS::RootedObject global(cx,JS::GetNonCCWObjectGlobal(promise));
    auto context=frame.OwnContext(global);Context::Scope home(context);
    MicrotasksScope annotation(context,MicrotasksScope::kDoNotRunMicrotasks);
    const bool collected=RunNativeGcRequest(isolate,request.gc);
    if(cx->isNativeExecutionTerminating())return;
    if(collected){(void)resolver->Resolve(context,Undefined(isolate));return;}
    JS::RootedValue error(cx);
    if(!JS_GetPendingException(cx,&error))return;
    JS_ClearPendingException(cx);
    (void)resolver->Reject(context,frame.OwnValue(error));
  }
};
void RetireNativeAsyncCollections(State& state){
  if(state.asyncCollections){state.asyncCollections->Shutdown();state.asyncCollections.reset();}
}
namespace {
void NativeExtrasCollectGarbage(const FunctionCallbackInfo<Value>& args){
  auto* isolate=args.GetIsolate();
  if(args.Length()==0){NativeMemoryServices::CollectForTesting(isolate);return;}
  auto& frame=Current(isolate);NativeGcRequest request;
  if(!ParseNativeGcRequest(frame.cx,Input(args[0]),&request))return;
  if(!request.async){(void)RunNativeGcRequest(isolate,request);return;}
  Local<Promise::Resolver> resolver;
  if(!Promise::Resolver::New(isolate->GetCurrentContext()).ToLocal(&resolver))return;
  auto state=frame.state;CHECK(state);
  try{
    if(!state->asyncCollections)state->asyncCollections=std::make_shared<NativeAsyncCollections>(state);
    state->asyncCollections->Post({std::move(request),Global<Promise::Resolver>(isolate,resolver)});
  }catch(const std::bad_alloc&){JS_ReportOutOfMemory(frame.cx);return;}
  args.GetReturnValue().Set(resolver->GetPromise());
}
void NativeExtrasGetContinuation(const FunctionCallbackInfo<Value>& args){
  args.GetReturnValue().Set(args.GetIsolate()->GetContinuationPreservedEmbedderDataV2());
}
void NativeExtrasSetContinuation(const FunctionCallbackInfo<Value>& args){
  args.GetIsolate()->SetContinuationPreservedEmbedderDataV2(args[0]);
}
void NativeExtrasTraceEnabled(const FunctionCallbackInfo<Value>& args){
  auto result=bridge::extras::NativeBuiltinIsTraceCategoryEnabled(args.GetIsolate(),bridge::extras::NativeBuiltinArguments(args));
  if(!result.IsEmpty())args.GetReturnValue().Set(result);
}
void NativeExtrasTrace(const FunctionCallbackInfo<Value>& args){
  auto result=bridge::extras::NativeBuiltinTrace(args.GetIsolate(),bridge::extras::NativeBuiltinArguments(args));
  if(!result.IsEmpty())args.GetReturnValue().Set(result);
}
}
bool InitializeNativeExtras(Frame& frame,Local<Context> context){
  JS::RootedObject storage(frame.cx,ExistingContextEmbedderStorage(frame,*context.get()));CHECK(storage);
  CHECK(JS::GetReservedSlot(storage,5).isUndefined());
  JS::RootedObject object(frame.cx,JS_NewObjectWithGivenProto(frame.cx,nullptr,nullptr));if(!object)return false;
  JS::RootedValue value(frame.cx,JS::ObjectValue(*object));auto binding=frame.Own<Object>(value);
  struct Method{const char* name;FunctionCallback callback;int length;};
  for(const auto& method:{Method{"getContinuationPreservedEmbedderData",NativeExtrasGetContinuation,0},
      Method{"setContinuationPreservedEmbedderData",NativeExtrasSetContinuation,1},
      Method{"isTraceCategoryEnabled",NativeExtrasTraceEnabled,1},Method{"trace",NativeExtrasTrace,5}}){
    Local<Function> function;if(!Function::New(context,method.callback,{},method.length,ConstructorBehavior::kThrow).ToLocal(&function))return false;
    auto name=String::NewFromUtf8(context->isolate,method.name).ToLocalChecked();function->SetName(name);
    if(!binding->CreateDataProperty(context,name,function).FromMaybe(false))return false;
  }
  JS::RootedObject global(frame.cx,JS::CurrentGlobalOrNull(frame.cx));CHECK(global);
  if(!InstallNativeConsole(frame.cx,global,object))return false;
  JS::SetReservedSlot(storage,5,JS::ObjectValue(*object));
  if(bridge::ExposedGcEnabled()){
    Local<Function> collect;
    if(!Function::New(context,NativeExtrasCollectGarbage,{},0,ConstructorBehavior::kThrow).ToLocal(&collect))return false;
    auto name=String::NewFromUtf8(context->isolate,"gc").ToLocalChecked();collect->SetName(name);
    if(!context->Global()->CreateDataProperty(context,name,collect).FromMaybe(false))return false;
  }
  return true;
}
Local<Object> Context::GetExtrasBindingObject(){
  auto& frame=Current(isolate);frame.state->AssertForeground();
  auto* storage=ExistingContextEmbedderStorage(frame,*this);CHECK(storage);
  JS::RootedValue value(frame.cx,JS::GetReservedSlot(storage,5));CHECK(value.isObject());
  // Constructed with the realm. This getter runs no script and does not clear
  // an already pending error/stop or allocate a replacement binding.
  return frame.Own<Object>(value);
}
}
#endif
