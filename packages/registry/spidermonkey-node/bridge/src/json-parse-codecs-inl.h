// WHY: C++ because it calls SpiderMonkey's C++ API from inside the bridge.
//
// JSON.parse, reporting a text that does not parse in V8's words. The engine
// still parses: the text is read again only to describe a failure.
#pragma once
#include "kandelo-node/json-syntax-error-inl.h"
namespace v8 {
namespace {
// Rewords the pending error when it says that |text| is not valid JSON. A
// reviver runs only after the whole text parsed, so an error that a JSON.parse
// inside it threw, which has its own text, never reaches the rewording.
bool DescribeJsonSyntaxError(JSContext* cx,JS::HandleString text){
  if(!JS_IsExceptionPending(cx))return true;
  JS::ExceptionStack pending(cx);
  if(!JS::StealPendingExceptionStack(cx,&pending))return false;
  if(pending.exception().isObject()&&pending.exception().toObject().is<js::ErrorObject>()){
    JS::RootedObject error(cx,&pending.exception().toObject());
    const auto* report=error->as<js::ErrorObject>().getErrorReport();
    if(report&&report->errorNumber==JSMSG_JSON_BAD_PARSE){
      JS::AutoStableStringChars chars(cx);
      if(!chars.init(cx,text))return false;
      try {
        std::u16string message;
        const size_t length=JS_GetStringLength(text);
        const bool found=chars.isLatin1()
            ?kandelo::node::JsonSyntaxErrorScanner(chars.latin1Chars(),length).Describe(&message)
            :kandelo::node::JsonSyntaxErrorScanner(chars.twoByteChars(),length).Describe(&message);
        if(found){
          JS::RootedString replacement(cx,JS_NewUCStringCopyN(cx,message.data(),message.size()));
          if(!replacement||!JS_DefineProperty(cx,error,"message",replacement,0))return false;
        }
      }catch(const std::bad_alloc&){JS_ReportOutOfMemory(cx);return false;}
    }
  }
  JS::SetPendingExceptionStack(cx,pending);
  return true;
}
bool ParseJson(JSContext* cx,unsigned argc,JS::Value* vp){
  auto args=JS::CallArgsFromVp(argc,vp);
  JS::RootedString text(cx,JS::ToString(cx,args.get(0)));
  if(!text)return false;
  // args.rval() is the caller's callee slot, where an error's stack finds this
  // function while it runs.
  JS::RootedValue result(cx);
  if(!JS_ParseJSONWithReviver(cx,text,args.get(1),&result)){
    (void)DescribeJsonSyntaxError(cx,text);
    return false;
  }
  args.rval().set(result);
  return true;
}
// Replaces the realm's JSON.parse before any script can see the engine's.
bool InstallJsonParse(JSContext* cx){
  JS::RootedObject json(cx);
  return JS_GetClassObject(cx,JSProto_JSON,&json)&&json&&
      JS_DefineFunction(cx,json,"parse",ParseJson,2,0);
}
}
}
