#ifndef KANDELO_ENGINE_CONSOLE_INL_H
#define KANDELO_ENGINE_CONSOLE_INL_H
// WHY C++: this is part of the V8 embedding API that Node compiles against,
// which the bridge implements inside the engine. Only C++ reaches it.
//
// V8 gives every context its own console object (bootstrapper.cc
// InstallConsole, builtins-console.cc). Script in a vm context sees it as the
// global `console`, and Node's inspector binding reads the same object from
// the extras binding. Its methods report to the inspector's console delegate.
// This bridge has no inspector, so no delegate is ever set and the methods
// return undefined, as V8's do without one.
namespace v8 {
namespace {
constexpr const char* kConsoleMethods[]={"debug","error","info","log","warn","dir","dirxml",
  "table","trace","group","groupCollapsed","groupEnd","clear","count","countReset","assert",
  "profile","profileEnd","time","timeLog","timeEnd","timeStamp"};
// console.context() builds a fresh object in V8's own order, which spells
// dirXml with a capital X.
constexpr const char* kConsoleContextMethods[]={"dir","dirXml","table","groupEnd","clear",
  "count","countReset","profile","profileEnd","debug","error","info","log","warn","trace",
  "group","groupCollapsed","assert","time","timeLog","timeEnd","timeStamp"};
const JSClass nativeConsoleTaskClass={"Object",0};
// The shared `run` function of console tasks, kept on createTask.
constexpr size_t kConsoleTaskRunSlot=0;

bool NativeConsoleMethod(JSContext*,unsigned argc,JS::Value* vp){
  JS::CallArgsFromVp(argc,vp).rval().setUndefined();return true;
}
bool DefineNativeConsoleMethods(JSContext* cx,JS::HandleObject target,
    const char* const* names,size_t count){
  for(size_t index=0;index<count;++index){
    if(!JS_DefineFunction(cx,target,names[index],NativeConsoleMethod,0,JSPROP_ENUMERATE))return false;
  }
  return true;
}
bool NativeConsoleContext(JSContext* cx,unsigned argc,JS::Value* vp){
  auto args=JS::CallArgsFromVp(argc,vp);
  JS::RootedObject context(cx,JS_NewPlainObject(cx));
  if(!context||!DefineNativeConsoleMethods(cx,context,kConsoleContextMethods,
      std::size(kConsoleContextMethods)))return false;
  args.rval().setObject(*context);return true;
}
bool NativeConsoleTaskRun(JSContext* cx,unsigned argc,JS::Value* vp){
  auto args=JS::CallArgsFromVp(argc,vp);
  if(!args.thisv().isObject()||JS::GetClass(&args.thisv().toObject())!=&nativeConsoleTaskClass){
    JS_ReportErrorASCII(cx,"'run' called with illegal receiver.");return false;
  }
  if(!args.get(0).isObject()||!JS::IsCallable(&args[0].toObject())){
    JS_ReportErrorASCII(cx,"First argument must be a function.");return false;
  }
  return JS::Call(cx,JS::UndefinedHandleValue,args[0],JS::HandleValueArray::empty(),args.rval());
}
bool NativeConsoleCreateTask(JSContext* cx,unsigned argc,JS::Value* vp){
  auto args=JS::CallArgsFromVp(argc,vp);
  if(!args.get(0).isString()||JS_GetStringLength(args[0].toString())==0){
    JS_ReportErrorASCII(cx,"First argument must be a non-empty string.");return false;
  }
  JS::RootedObject prototype(cx,JS::GetRealmObjectPrototype(cx));if(!prototype)return false;
  JS::RootedObject task(cx,JS_NewObjectWithGivenProto(cx,&nativeConsoleTaskClass,prototype));
  if(!task)return false;
  JS::RootedValue run(cx,js::GetFunctionNativeReserved(&args.callee(),kConsoleTaskRunSlot));
  if(!JS_DefineProperty(cx,task,"run",run,JSPROP_ENUMERATE))return false;
  args.rval().setObject(*task);return true;
}
bool InstallNativeConsole(JSContext* cx,JS::HandleObject global,JS::HandleObject extras){
  JS::RootedObject prototype(cx,JS_NewPlainObject(cx));if(!prototype)return false;
  JS::RootedObject console(cx,JS_NewObjectWithGivenProto(cx,nullptr,prototype));
  if(!console||!DefineNativeConsoleMethods(cx,console,kConsoleMethods,std::size(kConsoleMethods))||
     !JS_DefineFunction(cx,console,"context",NativeConsoleContext,1,JSPROP_ENUMERATE))return false;
  JS::RootedFunction createTask(cx,js::DefineFunctionWithReserved(cx,console,"createTask",
      NativeConsoleCreateTask,0,JSPROP_ENUMERATE));
  JS::RootedFunction run(cx,JS_NewFunction(cx,NativeConsoleTaskRun,0,0,"run"));
  if(!createTask||!run)return false;
  js::SetFunctionNativeReserved(JS_GetFunctionObject(createTask),kConsoleTaskRunSlot,
      JS::ObjectValue(*JS_GetFunctionObject(run)));
  JS::RootedId tag(cx,JS::PropertyKey::Symbol(JS::GetWellKnownSymbol(cx,JS::SymbolCode::toStringTag)));
  JSString* tagName=JS_AtomizeString(cx,"console");if(!tagName)return false;
  JS::RootedValue tagValue(cx,JS::StringValue(tagName));
  if(!JS_DefinePropertyById(cx,console,tag,tagValue,JSPROP_READONLY))return false;
  JS::RootedValue value(cx,JS::ObjectValue(*console));
  return JS_DefineProperty(cx,global,"console",value,0)&&
      JS_DefineProperty(cx,extras,"console",value,JSPROP_ENUMERATE);
}
}
}
#endif
