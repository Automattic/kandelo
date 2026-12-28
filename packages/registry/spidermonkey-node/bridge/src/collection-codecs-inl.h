#ifndef KANDELO_NODE_COLLECTION_CODECS_INL_H
#define KANDELO_NODE_COLLECTION_CODECS_INL_H
// Ordinary source-interface objects are the actual realm's SpiderMonkey
// collections/dates. No copied JS facade, constructor lookup or Node policy.
namespace v8 {
Local<Map> Map::New(Isolate* isolate){
  auto& frame=Current(isolate);NativeEntry entry(frame);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  JS::RootedObject object(frame.cx,JS::NewMapObject(frame.cx));if(!object)return {};
  JS::RootedValue value(frame.cx,JS::ObjectValue(*object));return frame.Own<Map>(value);
}
MaybeLocal<Map> Map::Set(Local<Context> context,Local<Value> key,Local<Value> input){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  Context::Scope home(context);
  JS::RootedObject object(frame.cx,&cell().value.toObject());
  JS::RootedValue name(frame.cx,Input(key)),value(frame.cx,Input(input));
  if(!JS_WrapObject(frame.cx,&object)||!JS_WrapValue(frame.cx,&name)||
      !JS_WrapValue(frame.cx,&value)||!JS::MapSet(frame.cx,object,name,value))return {};
  JS::RootedValue result(frame.cx,JS::ObjectValue(*object));return frame.Own<Map>(result);
}
Local<Set> Set::New(Isolate* isolate){
  auto& frame=Current(isolate);NativeEntry entry(frame);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  JS::RootedObject object(frame.cx,JS::NewSetObject(frame.cx));if(!object)return {};
  JS::RootedValue value(frame.cx,JS::ObjectValue(*object));return frame.Own<Set>(value);
}
MaybeLocal<Set> Set::Add(Local<Context> context,Local<Value> input){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  Context::Scope home(context);
  JS::RootedObject object(frame.cx,&cell().value.toObject());JS::RootedValue value(frame.cx,Input(input));
  if(!JS_WrapObject(frame.cx,&object)||!JS_WrapValue(frame.cx,&value)||!JS::SetAdd(frame.cx,object,value))return {};
  JS::RootedValue result(frame.cx,JS::ObjectValue(*object));return frame.Own<Set>(result);
}
namespace {
// V8 reads and changes a collection's own entries through the original
// builtins; SpiderMonkey's JS::Map* and JS::Set* functions do the same.
template<typename Operation>
Maybe<bool> CollectionQuery(const JS::Value& collection,Local<Context> context,Local<Value> key,Operation operation){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return Nothing<bool>();
  Context::Scope home(context);
  JS::RootedObject object(frame.cx,&collection.toObject());JS::RootedValue name(frame.cx,Input(key));bool result=false;
  if(!JS_WrapObject(frame.cx,&object)||!JS_WrapValue(frame.cx,&name)||!operation(frame.cx,object,name,&result))return Nothing<bool>();
  return Just(result);
}
JSObject* UnwrappedCollection(JSContext* cx,const JS::Value& collection){
  JS::RootedValue value(cx,collection);return UnwrapObject(cx,value);
}
// Map::AsArray is [key, value, key, value, ...]; Set::AsArray is its keys.
Local<Array> CollectionArray(const JS::Value& collection,bool map){
  CHECK(Frame::current);auto& frame=*Frame::current;NativeNoScriptEntry entry(frame);
  if(entry.Terminated())return {};
  JS::RootedObject object(frame.cx,UnwrappedCollection(frame.cx,collection));CHECK(object);
  JS::Rooted<JS::GCVector<JS::Value>> entries(frame.cx,JS::GCVector<JS::Value>(frame.cx));
  {
    JSAutoRealm home(frame.cx,object);
    if(!(map?object->as<js::MapObject>().getKeysAndValuesInterleaved(&entries):object->as<js::SetObject>().keys(&entries)))return {};
  }
  for(size_t i=0;i<entries.length();++i)if(!JS_WrapValue(frame.cx,entries[i]))return {};
  JS::RootedObject array(frame.cx,JS::NewArrayObject(frame.cx,JS::HandleValueArray::fromMarkedLocation(entries.length(),entries.begin())));if(!array)return {};
  JS::RootedValue value(frame.cx,JS::ObjectValue(*array));return frame.Own<Array>(value);
}
size_t CollectionSize(const JS::Value& collection,bool map){
  CHECK(Frame::current);auto& frame=*Frame::current;
  JS::RootedObject object(frame.cx,UnwrappedCollection(frame.cx,collection));CHECK(object);
  JSAutoRealm home(frame.cx,object);return map?JS::MapSize(frame.cx,object):JS::SetSize(frame.cx,object);
}
void ClearCollection(const JS::Value& collection,bool map){
  CHECK(Frame::current);auto& frame=*Frame::current;NativeNoScriptEntry entry(frame);
  if(entry.Terminated())return;
  JS::RootedObject object(frame.cx,UnwrappedCollection(frame.cx,collection));CHECK(object);
  JSAutoRealm home(frame.cx,object);CHECK(map?JS::MapClear(frame.cx,object):JS::SetClear(frame.cx,object));
}
}
size_t Map::Size()const{return CollectionSize(cell().value,true);}
void Map::Clear(){ClearCollection(cell().value,true);}
Local<Array> Map::AsArray()const{return CollectionArray(cell().value,true);}
MaybeLocal<Value> Map::Get(Local<Context> context,Local<Value> key){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  Context::Scope home(context);
  JS::RootedObject object(frame.cx,&cell().value.toObject());JS::RootedValue name(frame.cx,Input(key)),result(frame.cx);
  if(!JS_WrapObject(frame.cx,&object)||!JS_WrapValue(frame.cx,&name)||!JS::MapGet(frame.cx,object,name,&result))return {};
  return frame.Own<Value>(result);
}
Maybe<bool> Map::Has(Local<Context> context,Local<Value> key){
  return CollectionQuery(cell().value,context,key,[](JSContext* cx,JS::HandleObject object,JS::HandleValue name,bool* result){return JS::MapHas(cx,object,name,result);});
}
Maybe<bool> Map::Delete(Local<Context> context,Local<Value> key){
  return CollectionQuery(cell().value,context,key,[](JSContext* cx,JS::HandleObject object,JS::HandleValue name,bool* result){return JS::MapDelete(cx,object,name,result);});
}
size_t Set::Size()const{return CollectionSize(cell().value,false);}
void Set::Clear(){ClearCollection(cell().value,false);}
Local<Array> Set::AsArray()const{return CollectionArray(cell().value,false);}
Maybe<bool> Set::Has(Local<Context> context,Local<Value> key){
  return CollectionQuery(cell().value,context,key,[](JSContext* cx,JS::HandleObject object,JS::HandleValue name,bool* result){return JS::SetHas(cx,object,name,result);});
}
Maybe<bool> Set::Delete(Local<Context> context,Local<Value> key){
  return CollectionQuery(cell().value,context,key,[](JSContext* cx,JS::HandleObject object,JS::HandleValue name,bool* result){return JS::SetDelete(cx,object,name,result);});
}
MaybeLocal<Value> Date::New(Local<Context> context,double milliseconds){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);
  if(entry.Terminated()||JS_IsExceptionPending(frame.cx))return {};
  Context::Scope home(context);
  JS::RootedObject object(frame.cx,JS::NewDateObject(frame.cx,JS::TimeClip(milliseconds)));
  if(!object)return {};JS::RootedValue value(frame.cx,JS::ObjectValue(*object));return frame.OwnValue(value);
}
double Date::ValueOf()const{
  auto& frame=*Frame::current;frame.state->AssertForeground();
  JS::RootedObject object(frame.cx,UnwrapObject(frame.cx,cell().value));
  CHECK(object&&object->is<js::DateObject>());
  // V8 reads the internal date value without invoking user JavaScript. Use
  // the same pinned engine slot as serialization, preserving invalid-date NaN
  // and existing exceptions without consulting a replaceable valueOf method.
  return object->as<js::DateObject>().UTCTime().toNumber();
}
}
#endif
