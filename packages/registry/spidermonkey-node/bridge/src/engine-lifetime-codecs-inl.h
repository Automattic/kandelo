#ifndef KANDELO_ENGINE_LIFETIME_CODECS_INL_H
#define KANDELO_ENGINE_LIFETIME_CODECS_INL_H
// Engine scopes, persistent roots and native callback transport. Node's real
// Environment and platform retain policy, producer retirement and loop ownership.
namespace v8 {
size_t NewEternalRoot(Isolate* isolate,Local<Data> input){
  auto& frame=Current(isolate);CheckNativePrimitiveAccess(frame);
  CHECK(!input.IsEmpty()&&input->cell().context==frame.cx);
  try {
    auto root=RetainRoot(isolate,input);
    const size_t index=frame.state->eternalRoots.size();
    frame.state->eternalRoots.push_back(std::move(root));return index;
  }catch(const std::bad_alloc&){
    bridge::FatalOutOfMemory(isolate,"Native Eternal root allocation",false);
  }
}
Local<Data> ReadEternalRoot(Isolate* isolate,size_t index){
  auto state=isolate->owner.lock();CHECK(state&&state->cx==js::TlsContext.get());
  state->AssertForeground();CHECK_LT(index,state->eternalRoots.size());
  return Local<Data>(state->eternalRoots[index].get());
}
// Native-only cleanup leaves an existing failure visible and restores exactly
// its status/value/stack, using the engine's existing exception-state API.
struct PreserveNativeFailure {
  JSContext* cx;
  JS::ExceptionStatus status;
  JS::RootedValue value;
  JS::Rooted<js::SavedFrame*> stack;
  explicit PreserveNativeFailure(JSContext* input)
      :cx(input),status(cx->exceptionStatus()),value(cx),stack(cx){
    if(cx->isExceptionPending()){
      value=cx->getPendingExceptionUnwrapped();stack=cx->getPendingExceptionStack();
    }
  }
  ~PreserveNativeFailure(){
    if(status!=JS::ExceptionStatus::None)cx->restorePendingExceptionState(status,value,stack);
  }
};
struct WeakGlobalCallback {
  std::function<void(Isolate*)> callback;
  uv_thread_t foreground=uv_thread_self();
  bool cancelled=false,registered=true;
  explicit WeakGlobalCallback(std::function<void(Isolate*)> input):callback(std::move(input)) {}
};
struct GlobalRoot {
  std::weak_ptr<State> state;
  // The C++ wrapper remains stable across weak/strong transitions. Only its
  // PersistentRootedValue registration changes, so borrowing the native Local
  // never exposes a moving JS pointer or accidentally keeps a weak target alive.
  std::unique_ptr<Data> strong;
  // A weak target is what V8 lets a Global hold weakly: an object or a
  // symbol. A tenured object or a symbol (never a nursery cell) sits in this
  // edge, which the major collector's weak-pointer phase updates; undefined
  // means the target is gone or was never set. A unique symbol is held by its
  // runtime-wide shared symbol, not by one zone's local wrapper: the wrapper
  // in the Global's zone can die while script in another zone still holds the
  // symbol, and only the shared symbol lives exactly as long as any holder.
  // Readers turn it back into a local symbol with WrapWeakTarget.
  JS::Heap<JS::Value> weak;
  // A nursery post-barrier would make this edge strong during minor GC.
  // The nursery weak observer updates this pointer before nursery storage is
  // reclaimed. Tenured targets stay in the major collector's weak-edge table.
  JSObject* nurseryWeak = nullptr;
  bool weakMode=false;

  // V8 holds symbols weakly, but the symbol registry and the well-known
  // symbols keep theirs alive for the life of the isolate, so a weak Global
  // to one never empties. SpiderMonkey's registry is itself weak, so only a
  // strong edge gives the same lifetime. ECMAScript agrees that neither kind
  // can be held weakly (CanBeHeldWeakly). Such a Global is weak in mode, with
  // its target still in the strong cell and no entry in weakGlobals.
  static bool OutlivesWeakEdges(JS::Value target) {
    return target.isSymbol() &&
           (target.toSymbol()->code() == JS::SymbolCode::InSymbolRegistry ||
            target.toSymbol()->isWellKnownSymbol());
  }
  bool HoldsPinnedTarget() const {
    return weakMode && strong && strong->cell().value.initialized();
  }

  bool HasWeakTarget() const {
    return nurseryWeak || weak.unbarrieredGet().isGCThing() ||
           HoldsPinnedTarget();
  }

  // Undefined when there is no live target.
  JS::Value ReadWeakTarget() const {
    if (nurseryWeak) return JS::ObjectValue(*nurseryWeak);
    if (HoldsPinnedTarget()) return strong->cell().value.get();
    return weak.get();
  }

  void SetWeakTarget(JS::Value target) {
    CHECK(target.isUndefined() || target.isObject() || target.isSymbol());
    nurseryWeak = nullptr;
    if (target.isSymbol()) {
      weak = JS::SymbolValue(js::UnwrapSymbol(target.toSymbol()));
    } else if (target.isObject() && js::gc::IsInsideNursery(&target.toObject())) {
      weak = JS::UndefinedValue();
      nurseryWeak = &target.toObject();
    } else {
      weak = target;
    }
  }
  void ClearWeakTarget() { SetWeakTarget(JS::UndefinedValue()); }
  std::shared_ptr<WeakGlobalCallback> weakCallback;
  GlobalRoot* inventoryPrevious=nullptr;
  GlobalRoot* inventoryNext=nullptr;
  bool inventoried=false;
  ~GlobalRoot(){
    if(!inventoried)return;
    if(auto owner=state.lock()){
      std::lock_guard lock(owner->globalRootsMutex);
      if(inventoryPrevious)inventoryPrevious->inventoryNext=inventoryNext;
      else {CHECK(owner->globalRootsHead==this);owner->globalRootsHead=inventoryNext;}
      if(inventoryNext)inventoryNext->inventoryPrevious=inventoryPrevious;
    }
  }
};
// Wrap a value read from a weak Global into cx's current realm. A unique
// symbol comes back as its shared symbol (see GlobalRoot::weak), which script
// never sees: give it this zone's local wrapper first, as a cross-zone symbol
// wrap does, then wrap as for any other value.
bool WrapWeakTarget(JSContext* cx,JS::MutableHandleValue value){
  if(value.isSymbol()&&value.toSymbol()->isUnique()&&value.toSymbol()->isShared()){
    JS::Rooted<JS::Symbol*> symbol(cx,value.toSymbol());
    if(!cx->wrapOrRecordRef(&symbol))return false;
    value.setSymbol(symbol);
  }
  return JS_WrapValue(cx,value);
}
std::pair<size_t,size_t> NativeGlobalHandleBytes(State& state){
  std::lock_guard lock(state.globalRootsMutex);size_t capacity=0,used=0;
  for(auto* root=state.globalRootsHead;root;root=root->inventoryNext){
    CHECK_LE(sizeof(GlobalRoot),SIZE_MAX-capacity);capacity+=sizeof(GlobalRoot);
    const bool occupied=root->weakMode?root->HasWeakTarget():
        root->strong&&root->strong->cell().value.initialized();
    if(occupied){CHECK_LE(sizeof(GlobalRoot),SIZE_MAX-used);used+=sizeof(GlobalRoot);}
  }
  return {capacity,used};
}
void CancelGlobalCallback(const std::shared_ptr<GlobalRoot>& root) {
  if(root&&root->weakCallback)root->weakCallback->cancelled=true;
}
std::shared_ptr<GlobalRoot> NewGlobalRoot(Isolate* isolate,Local<Data> value) {
  auto& frame=Current(isolate);CHECK(!value.IsEmpty());
  auto root=std::make_shared<GlobalRoot>();root->state=frame.state;root->strong=RetainRoot(isolate,value);
  {
    std::lock_guard lock(frame.state->globalRootsMutex);
    root->inventoryNext=frame.state->globalRootsHead;
    if(root->inventoryNext)root->inventoryNext->inventoryPrevious=root.get();
    frame.state->globalRootsHead=root.get();root->inventoried=true;
  }
  return root;
}
Local<Data> ReadGlobalRoot(Isolate* isolate,const std::shared_ptr<GlobalRoot>& root) {
  auto& frame=Current(isolate);if(!root)return {};
  CHECK(root->state.lock()==frame.state);frame.state->AssertForeground();
  JS::RootedValue value(frame.cx);
  if (root->weakMode) {
    value = root->ReadWeakTarget();
    if (value.isUndefined()) return {};
  }
  else {if(!root->strong||!root->strong->cell().value.initialized())return {};value=root->strong->cell().value;}
  if(root->strong->IsValue()&&!WrapWeakTarget(frame.cx,&value))return {};return frame.OwnClone(*root->strong,value);
}
bool GlobalRootIsEmpty(const std::shared_ptr<GlobalRoot>& root) {
  if(!root)return true;
  if(auto state=root->state.lock())state->AssertForeground();
  return root->weakMode?!root->HasWeakTarget():!root->strong||!root->strong->cell().value.initialized();
}
void MakeGlobalWeak(Isolate* isolate,const std::shared_ptr<GlobalRoot>& root) {
  auto& frame=Current(isolate);CHECK(root&&root->state.lock()==frame.state&&!root->weakMode&&root->strong);
  frame.state->AssertForeground();
  JS::RootedValue target(frame.cx,root->strong->cell().value);
  if (GlobalRoot::OutlivesWeakEdges(target)) {
    root->weakMode = true;
    return;
  }
  if (!target.isSymbol()) {
    // Contexts and templates are Data rather than public JavaScript Values,
    // but their actual collector backing is still an object. Preserve the
    // typed native wrapper/factory while weakening that real object edge.
    CHECK(target.isObject());
    JSObject* object=UnwrapObject(frame.cx,target);CHECK(object);
    target.setObject(*object);
  }
  frame.state->weakGlobals.push_back(root);
  root->SetWeakTarget(target);
  root->weakMode = true;
  root->strong->cell().value.reset();
}
void UpdateEngineWeakEdges(JSTracer* tracer,void* raw) {
  auto* state=static_cast<State*>(raw);
  if (state->cppHeap) state->cppHeap->UpdateWeakEdges(RootTraceContext{tracer});
  UpdateNativeHeapWeakEdges(*state,tracer);
  for(auto it=state->weakGlobals.begin();it!=state->weakGlobals.end();){
    auto& root=*it;
    if(root.use_count()==1){root->ClearWeakTarget();it=state->weakGlobals.erase(it);}
    else {
      if(root->weak.unbarrieredGet().isGCThing()&&!js::gc::TraceWeakEdge(tracer,&root->weak))
        root->weak.unbarrieredSet(JS::UndefinedValue());
      ++it;
    }
  }
}
// Clear all edges for the collecting phase before delivering callbacks.
// Parameter callbacks may retire native resources without allocating GC cells
// or invoking JavaScript. Deliver before the mutator can reuse a native owner.
void DeliverEngineWeakCallbacks(State* state) {
  state->AssertForeground();
  for(size_t index=0;index<state->weakGlobals.size();++index){
    auto root=state->weakGlobals[index];auto callback=root->weakCallback;
    if(!root->weakMode||root->HasWeakTarget()||!callback||callback->cancelled)continue;
    callback->cancelled=true;
    CHECK(!state->deliveringWeakCallback);
    state->deliveringWeakCallback=true;
    auto restore=mozilla::MakeScopeExit([&]{state->deliveringWeakCallback=false;});
    callback->callback(&state->isolate);
    CHECK(!callback->registered);
  }
}
void FinalizeEngineWeakCallbacks(JS::GCContext*, JSFinalizeStatus status, void* raw) {
  if (status == JSFINALIZE_GROUP_START) {
    DeliverEngineWeakCallbacks(static_cast<State*>(raw));
  }
}
void UpdateEngineNurseryWeakEdges(JSContext* cx, void* profiler) {
  auto it = nativeEngineOwners.find(cx);
  CHECK(it != nativeEngineOwners.end());
  auto* state = it->second.get();
  state->AssertForeground();
  for (const auto& root : state->weakGlobals) {
    if (js::gc::Cell* target = root->nurseryWeak) {
      const bool survives = js::Nursery::getForwardedPointer(&target);
      root->SetWeakTarget(survives ? JS::ObjectValue(*static_cast<JSObject*>(target))
                                   : JS::UndefinedValue());
    }
  }
  if (profiler) UpdateNativeHeapNurseryEdges(cx, profiler);
  DeliverEngineWeakCallbacks(state);
  // Dead promises may release their native persistent long before a major GC.
  std::erase_if(state->weakGlobals, [](const auto& root) {
    return root.use_count() == 1;
  });
}
}

namespace v8 {
namespace {
std::shared_ptr<State> ScopeOwner(Isolate* isolate){
  CHECK(isolate);auto owner=isolate->owner.lock();CHECK(owner);
  // Node creates main/worker contexts on their own threads. Taking a native
  // lock cannot migrate SpiderMonkey's JSContext or make foreign roots safe.
  owner->AssertForeground();CHECK(owner->cx==js::TlsContext.get());return owner;
}
Isolate* CheckEscapableParent(Isolate* isolate){
  ScopeOwner(isolate)->CheckLocalHandleAllocation();return isolate;
}
}
struct LockerData {
  std::shared_ptr<State> owner;
  std::unique_lock<std::recursive_mutex> lock;
  LockerData* previous;
  inline static thread_local LockerData* current=nullptr;
  explicit LockerData(Isolate* isolate)
      :owner(ScopeOwner(isolate)),lock(owner->engineMutex),previous(current){
    CHECK(owner->lockerDepth<SIZE_MAX);++owner->lockerDepth;current=this;
  }
  ~LockerData(){
    owner->AssertForeground();CHECK(owner->cx==js::TlsContext.get());
    CHECK(current==this&&owner->lockerDepth);current=previous;--owner->lockerDepth;
  }
};
Locker::Locker(Isolate* isolate):data_(std::make_unique<LockerData>(isolate)){}
Locker::~Locker()=default;
bool Locker::IsLocked(Isolate* isolate){
  // Query only this thread's actual lock stack. Do not read a foreign context
  // or race another thread's mutable lock bookkeeping.
  for(auto* lock=LockerData::current;lock;lock=lock->previous)
    if(&lock->owner->isolate==isolate)return true;
  return false;
}
struct SealHandleScopeData {
  std::shared_ptr<State> owner;
  const size_t level;
  const std::optional<size_t> previousLevel;
  SealHandleScopeData* previous;
  explicit SealHandleScopeData(Isolate* isolate):owner(ScopeOwner(isolate)),
      level(owner->handleScopeLevel),previousLevel(owner->sealedHandleLevel),previous(owner->activeHandleSeal){
    owner->sealedHandleLevel=level;owner->activeHandleSeal=this;
  }
  ~SealHandleScopeData(){
    owner->AssertForeground();CHECK(owner->cx==js::TlsContext.get());
    CHECK(owner->activeHandleSeal==this&&owner->handleScopeLevel==level);
    owner->sealedHandleLevel=previousLevel;owner->activeHandleSeal=previous;
  }
};
SealHandleScope::SealHandleScope(Isolate* isolate):data_(std::make_unique<SealHandleScopeData>(isolate)){}
SealHandleScope::~SealHandleScope()=default;
struct IsolateScopeData {
  std::shared_ptr<State> owner;
  IsolateScopeData* previous;
  inline static thread_local IsolateScopeData* current=nullptr;
  explicit IsolateScopeData(Isolate* isolate):owner(isolate->owner.lock()),previous(current){
    CHECK(owner&&owner->cx==js::TlsContext.get());current=this;
  }
  ~IsolateScopeData(){CHECK(current==this);current=previous;}
};
Isolate::Scope::Scope(Isolate* isolate):data_(std::make_unique<IsolateScopeData>(isolate)){}
Isolate::Scope::~Scope()=default;
struct HandleScopeEntry {
  std::shared_ptr<State> state;
  JSContext* cx;
  JS::RootedObject realm;
  Frame frame;
  explicit HandleScopeEntry(std::shared_ptr<State> input)
    :state(std::move(input)),cx(state->cx),realm(cx,JS::CurrentGlobalOrNull(cx)),
     frame(cx,realm,state,nullptr,Domain::Environment){
    CHECK(cx==js::TlsContext.get());
    // A handle scope owns roots, not a principal realm. Context::Scope enters
    // an explicitly supplied live context when the caller actually needs one.
  }
};
HandleScope::HandleScope(Isolate* isolate){
  auto state=isolate->owner.lock();CHECK(state&&state->cx==js::TlsContext.get());
  state->AssertForeground();
  if(!Frame::current||Frame::current->state!=state)entry_=std::make_unique<HandleScopeEntry>(state);
  frame_=&Current(isolate);previous_=frame_->roots.size();previousContexts_=frame_->contexts.size();
  previousLevel_=state->handleScopeLevel;previousScope_=state->activeHandleScope;
  CHECK(previousLevel_<SIZE_MAX);++state->handleScopeLevel;state->activeHandleScope=this;
}
HandleScope::~HandleScope(){
  auto& state=*frame_->state;state.AssertForeground();
  CHECK(state.activeHandleScope==this&&state.handleScopeLevel==previousLevel_+1);
  CHECK(!state.sealedHandleLevel||*state.sealedHandleLevel<state.handleScopeLevel);
  frame_->contexts.resize(previousContexts_);frame_->roots.resize(previous_);
  state.handleScopeLevel=previousLevel_;state.activeHandleScope=previousScope_;
}
void HandleScope::CheckEscape()const{
  CHECK(frame_->state->activeHandleScope==this);
  frame_->state->CheckLocalHandleAllocation(previousLevel_);
}
EscapableHandleScope::EscapableHandleScope(Isolate* isolate):HandleScope(CheckEscapableParent(isolate)){}

// This maintained patch relocates both complete V8 queue methods. The normal
// preparation path verifies and stages their complete source input first.
#include "kandelo-node/native-interrupt-upstream/deps/v8/src/execution/kandelo-native-interrupts.inc"

Isolate::~Isolate(){
  CheckNativeIsolateReleased(this);
  std::lock_guard lock(native_interrupt_mutex_);
  CHECK(api_interrupts_queue_.empty()&&!native_interrupts_accepting_);
}
void Isolate::InitializeNativeInterrupts(State& state) {
  CHECK(state.cx && state.cx == js::TlsContext.get() && !native_interrupt_state_);
  native_interrupt_state_ = &state;
  native_interrupts_accepting_ = true;
}
void Isolate::RequestNativeInterruptDelivery() {
  // RequestInterrupt holds the queue mutex. The owning State outlives
  // admission and is retired only after all producers have stopped.
  CHECK(native_interrupt_state_);
  JS_RequestInterruptCallback(native_interrupt_state_->cx);
}
void Isolate::DrainNativeInterruptsForCleanup(){
  auto state=owner.lock();CHECK(state&&state->cx==js::TlsContext.get());
  JSContext* cx=state->cx;js::AssertHeapIsIdle();CHECK_THREAD(cx);
  // AutoSaveExceptionState clears the pending error while saving it. Native
  // retirement must leave it visible to callbacks and restore its exact status
  // and unwrapped value/stack without allocation or an error interceptor.
  PreserveNativeFailure preserve(cx);
  Isolate::DisallowJavascriptExecutionScope noJavascript(this,
      Isolate::DisallowJavascriptExecutionScope::CRASH_ON_FAILURE);
  ++native_interrupt_delivery_depth_;
  auto leave=mozilla::MakeScopeExit([&]{--native_interrupt_delivery_depth_;});
  InvokeApiInterruptCallbacks();
}
void Isolate::CloseNativeInterrupts(){
  auto state=owner.lock();CHECK(state&&state->cx==js::TlsContext.get());
  CHECK_EQ(native_interrupt_delivery_depth_,size_t(0));
  // Actual producer owners must already be joined. Drain callbacks posted by
  // callbacks before closing admission, rather than dropping their payloads.
  DrainNativeInterruptsForCleanup();
  std::lock_guard lock(native_interrupt_mutex_);
  CHECK(api_interrupts_queue_.empty());
  native_interrupts_accepting_ = false;
  native_interrupt_state_ = nullptr;
}
static bool DispatchNativeEngineInterrupts(JSContext* cx){
  CHECK(cx==js::TlsContext.get());
  auto it=nativeEngineOwners.find(cx);if(it==nativeEngineOwners.end())return true;
  auto state=it->second;state->isolate.DrainNativeInterruptsForCleanup();
  // This native void-callback transport does not request cancellation. Other
  // registered callbacks still run and retain their own false/error result.
  return true;
}
static bool RegisterNativeEngineState(const std::shared_ptr<State>& state){
  JSContext* cx=state->cx;CHECK(cx==js::TlsContext.get());state->AssertForeground();
  CHECK(!nativeEngineOwners.contains(cx));state->isolate.owner=state;
  if(!JS_AddWeakPointerZonesCallback(cx,UpdateEngineWeakEdges,state.get())){
    JS_ReportOutOfMemory(cx);return false;
  }
  if(!JS_AddFinalizeCallback(cx,FinalizeEngineWeakCallbacks,state.get())){
    JS_RemoveWeakPointerZonesCallback(cx,UpdateEngineWeakEdges);
    JS_ReportOutOfMemory(cx);return false;
  }
  if(!JS_AddInterruptCallback(cx,DispatchNativeEngineInterrupts)){
    JS_RemoveFinalizeCallback(cx,FinalizeEngineWeakCallbacks);
    JS_RemoveWeakPointerZonesCallback(cx,UpdateEngineWeakEdges);
    JS_ReportOutOfMemory(cx);return false;
  }
  try {nativeEngineOwners.emplace(cx,state);}
  catch(const std::bad_alloc&){
    JS_RemoveFinalizeCallback(cx,FinalizeEngineWeakCallbacks);
    JS_RemoveWeakPointerZonesCallback(cx,UpdateEngineWeakEdges);
    JS_ReportOutOfMemory(cx);return false;
  }
  CHECK(!cx->nativeNurseryWeakObserver);
  cx->nativeNurseryWeakObserver = UpdateEngineNurseryWeakEdges;
  state->isolate.InitializeNativeInterrupts(*state);
  bridge::RegisterProcessContext();
  return true;
}
static void RetireNativeEngineState(JSContext* cx){
  CHECK(cx==js::TlsContext.get());
  auto it=nativeEngineOwners.find(cx);if(it==nativeEngineOwners.end())return;
  auto state=it->second;state->isolate.CloseNativeInterrupts();
  CHECK(!state->lockerDepth&&!state->handleScopeLevel&&!state->activeHandleScope);
  CHECK(!state->activeHandleSeal&&!state->sealedHandleLevel);
  // The heap must have completed its actual retirement while this context and
  // its native owner registry still exist.
  CHECK(!state->cppHeap);
  RestoreNativeModuleHooks(*state);
  CHECK(!Frame::current||Frame::current->state!=state);
  for(auto* scope=IsolateScopeData::current;scope;scope=scope->previous)CHECK(scope->owner!=state);
  // Original Node owners must already have released their native weak handles.
  // Retire only orphaned bookkeeping, never live native objects or callbacks.
  for(auto& root:state->weakGlobals){
    CHECK_EQ(root.use_count(),1);CHECK(root->strong&&!root->strong->cell().value.initialized());
    CHECK(!root->weakCallback||!root->weakCallback->registered);root->ClearWeakTarget();
  }
  state->weakGlobals.clear();
  CHECK(cx->nativeNurseryWeakObserver == UpdateEngineNurseryWeakEdges);
  cx->nativeNurseryWeakObserver = nullptr;
  // Drop every engine-owned strong root while the context and GC callbacks
  // still exist. A copied Eternal contains an index, never an owning JS edge.
  state->eternalRoots.clear();state->apiSymbols.clear();state->apiPrivateNames.clear();
  state->undefinedConstant.reset();state->nullConstant.reset();
  state->trueConstant.reset();state->falseConstant.reset();
  state->emptyStringConstant.reset();
  JS_RemoveFinalizeCallback(cx,FinalizeEngineWeakCallbacks);
  JS_RemoveWeakPointerZonesCallback(cx,UpdateEngineWeakEdges);
  state->continuationData.reset();state->compilationOrigins.reset();
  nativeEngineOwners.erase(it);
  bridge::RetireProcessContext();
}
}
#endif
