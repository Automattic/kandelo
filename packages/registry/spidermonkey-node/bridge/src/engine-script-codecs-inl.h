#ifndef KANDELO_ENGINE_SCRIPT_CODECS_INL_H
#define KANDELO_ENGINE_SCRIPT_CODECS_INL_H

// Engine records and transport only. Resolution, format selection, module
// caches, bootstrap and public vm policy remain in their original Node owners.
namespace v8 {
namespace {
enum NativeScriptSlot {ScriptInfo,ScriptText,ScriptResource,ScriptMap,ScriptHost,
  ScriptOriginal,ScriptBound,ScriptSlots};
struct NativeScriptInfo {
  RefPtr<JS::Stencil> stencil;
  kandelo::node::cache::Description cache;
  Data::RootFactory hostFactory=nullptr;
  Module::SyntheticModuleEvaluationSteps evaluation=nullptr;
  ScriptOriginOptions options;
  int line=0,column=0,identity=0;
};
void FinalizeNativeScript(JS::GCContext*,JSObject* object){
  const auto info=JS::GetReservedSlot(object,ScriptInfo);
  if(!info.isUndefined())delete static_cast<NativeScriptInfo*>(info.toPrivate());
}
const JSClassOps nativeScriptOps={nullptr,nullptr,nullptr,nullptr,nullptr,nullptr,FinalizeNativeScript};
const JSClass nativeScriptClass={"NodeEngineScript",
  JSCLASS_HAS_RESERVED_SLOTS(ScriptSlots)|JSCLASS_FOREGROUND_FINALIZE,&nativeScriptOps};
const JSClass nativeRequestClass={"NodeEngineModuleRequest",JSCLASS_HAS_RESERVED_SLOTS(5)};
const JSClass nativeLoadResultClass={"NodeEngineLoadResult",JSCLASS_HAS_RESERVED_SLOTS(2)};
NativeScriptInfo& ScriptInfoFor(JSObject* record){
  CHECK(JS::GetClass(record)==&nativeScriptClass);
  return *static_cast<NativeScriptInfo*>(JS::GetReservedSlot(record,ScriptInfo).toPrivate());
}
JSObject* ScriptRecord(const Data& data){
  CHECK(data.cell().context==js::TlsContext.get()&&data.cell().value.isObject());
  auto* object=js::UncheckedUnwrapWithoutExpose(&data.cell().value.toObject());
  CHECK(JS::GetClass(object)==&nativeScriptClass);return object;
}
js::ModuleObject* ModuleObjectFor(const Data& data){
  CHECK(data.cell().context==js::TlsContext.get()&&data.cell().value.isObject());
  auto* object=js::UncheckedUnwrapWithoutExpose(&data.cell().value.toObject());
  CHECK(object->is<js::ModuleObject>());return &object->as<js::ModuleObject>();
}
JSObject* ModuleOrigin(js::ModuleObject* module){
  auto value=JS::GetModulePrivate(module);
  CHECK(value.isObject()&&JS::GetClass(&value.toObject())==&nativeScriptClass);
  return &value.toObject();
}
JSObject* RequestRecord(const Data& data){
  CHECK(data.cell().context==js::TlsContext.get()&&data.cell().value.isObject());
  auto* object=js::UncheckedUnwrapWithoutExpose(&data.cell().value.toObject());
  CHECK(JS::GetClass(object)==&nativeRequestClass);return object;
}
Local<Value> NativeScriptValue(JSObject* record,NativeScriptSlot slot){
  auto& frame=*Frame::current;JS::RootedValue value(frame.cx,JS::GetReservedSlot(record,slot));
  if(!JS_WrapValue(frame.cx,&value))return {};return frame.OwnValue(value);
}
js::ScriptSource* StencilSource(JSObject* record){
  auto& info=ScriptInfoFor(record);CHECK(info.stencil);
  return info.stencil->getInitial()->source.get();
}
// The caller's origin for a script compiled through this bridge. Any other
// source, such as eval code, maps to its own engine start.
NativeSourceOrigin ReadNativeSourceOrigin(JSScript* script){
  const auto* source=script->scriptSource();
  const auto value=JS::GetScriptPrivate(script);
  if(value.isObject()){
    auto* object=js::UncheckedUnwrapWithoutExpose(&value.toObject());
    if(JS::GetClass(object)==&nativeScriptClass){
      const auto& info=ScriptInfoFor(object);
      if(info.stencil&&info.stencil->getInitial()->source.get()==source)
        return {info.line,info.column,info.cache.kind==kandelo::node::cache::Kind::Function};
    }
  }
  return {int64_t(source->startLine())-1,int64_t(source->startColumn().oneOriginValue())-1};
}

JSObject* NewScriptRecord(Frame& frame,const ScriptCompiler::Source& source,
    RefPtr<JS::Stencil> stencil,ScriptCompiler::CompileOptions flags=ScriptCompiler::kNoCompileOptions){
  try {
    auto info=std::make_unique<NativeScriptInfo>();info->stencil=std::move(stencil);
    auto& origin=source.NativeOrigin();info->line=origin.LineOffset();info->column=origin.ColumnOffset();
    info->options=origin.Options();
    info->cache.kind=origin.Options().IsModule()?kandelo::node::cache::Kind::Module:kandelo::node::cache::Kind::Script;
    info->cache.flags=uint32_t(flags)&uint32_t(ScriptCompiler::kEagerCompile);
    info->cache.originFlags=origin.Options().Flags();
    do {info->identity=int(++frame.state->nextModuleIdentityHash&INT_MAX);}while(!info->identity);
    JS::RootedObject record(frame.cx,JS_NewObjectWithGivenProto(frame.cx,&nativeScriptClass,nullptr));
    if(!record)return nullptr;
    JS::RootedValue text(frame.cx,Input(source.NativeSourceString()));
    if(!JS_WrapValue(frame.cx,&text))return nullptr;
    JS::RootedString sourceText(frame.cx,text.toString());JS::AutoStableStringChars sourceChars(frame.cx);
    if(!sourceChars.initTwoByte(frame.cx,sourceText))return nullptr;
    kandelo::node::cache::Fingerprint fingerprint;
    fingerprint.Text(sourceChars.twoByteChars(),JS_GetStringLength(sourceText));info->cache.source=fingerprint.value;
    JS::SetReservedSlot(record,ScriptText,text);
    for(auto item:{std::pair{ScriptResource,origin.ResourceName()},std::pair{ScriptMap,origin.SourceMapUrl()}}){
      JS::RootedValue value(frame.cx,item.second.IsEmpty()?JS::UndefinedValue():Input(item.second));
      if(!JS_WrapValue(frame.cx,&value))return nullptr;
      JS::SetReservedSlot(record,item.first,value);
    }
    auto host=origin.GetHostDefinedOptions();
    if(!host.IsEmpty()){
      JS::RootedValue value(frame.cx,Input(host));if(!JS_WrapValue(frame.cx,&value))return nullptr;
      JS::SetReservedSlot(record,ScriptHost,value);info->hostFactory=host->RootFactoryForStorage();
    }
    JS::SetReservedSlot(record,ScriptInfo,JS::PrivateValue(info.release()));return record;
  }catch(const std::bad_alloc&){JS_ReportOutOfMemory(frame.cx);return nullptr;}
}
JSContext* NativeCompilationContext(JSContext* cx){
  JS::ContextOptionsRef(cx).compileOptions().setSourcePhaseImports(bridge::SourcePhaseImportsEnabled());
  return cx;
}
// Keep the parser's report category and source information. These literal
// diagnostics take no format arguments. The module parser retains its own
// diagnostic for an import nested inside an otherwise valid module.
template <bool InModule>
const JSErrorFormatString* NodeParserErrorFormat(void* data, unsigned number) {
  static constexpr auto constInitializer = NodeDiagnosticFormat(
      "JSMSG_BAD_CONST_DECL", node_diagnostics::kMissingConstInitializer);
  static constexpr auto destructuringInitializer = NodeDiagnosticFormat(
      "JSMSG_BAD_DESTRUCT_DECL", node_diagnostics::kMissingDestructuringInitializer);
  static constexpr auto scriptImport = NodeDiagnosticFormat(
      "JSMSG_IMPORT_DECL_AT_TOP_LEVEL", node_diagnostics::kScriptImport);
  static constexpr auto scriptImportMeta = NodeDiagnosticFormat(
      "JSMSG_IMPORT_META_OUTSIDE_MODULE", node_diagnostics::kScriptImportMeta);
  static constexpr auto awaitOutsideAsync = NodeDiagnosticFormat(
      "JSMSG_AWAIT_OUTSIDE_ASYNC_OR_MODULE", node_diagnostics::kAwaitNotInAsyncContext);
  static constexpr auto awaitInParameter = NodeDiagnosticFormat(
      "JSMSG_AWAIT_IN_PARAMETER", node_diagnostics::kAwaitExpressionFormalParameter);
  switch (number) {
    case JSMSG_BAD_CONST_DECL:
      return &constInitializer;
    case JSMSG_BAD_DESTRUCT_DECL:
      return &destructuringInitializer;
    case JSMSG_IMPORT_DECL_AT_TOP_LEVEL:
      if (!InModule) return &scriptImport;
      break;
    case JSMSG_IMPORT_META_OUTSIDE_MODULE:
      return &scriptImportMeta;
    case JSMSG_AWAIT_OUTSIDE_ASYNC_OR_MODULE:
      return &awaitOutsideAsync;
    case JSMSG_AWAIT_IN_PARAMETER:
      return &awaitInParameter;
    default:
      break;
  }
  return js::GetErrorMessage(data, number);
}

// V8's name for the token a parser diagnostic describes. The engine supplies
// canonical token metadata, never source text: an identifier or reserved
// word carries its word, and punctuators read as their quoted description.
using node_diagnostics::UnexpectedToken;
UnexpectedToken NodeUnexpectedToken(const JS::ParserDiagnostic& diagnostic) {
  using js::frontend::TokenKind;
  const auto kind = TokenKind(diagnostic.actualToken);
  if (diagnostic.escaped && diagnostic.word) {
    for (const char* word : node_diagnostics::kEscapableReservedWords)
      if (!std::strcmp(word, diagnostic.word)) return UnexpectedToken::EscapedKeyword;
    return UnexpectedToken::Identifier;
  }
  switch (kind) {
    case TokenKind::Eof: return UnexpectedToken::EndOfInput;
    case TokenKind::Number: case TokenKind::BigInt: return UnexpectedToken::Number;
    case TokenKind::String: return UnexpectedToken::String;
    case TokenKind::TemplateHead: case TokenKind::NoSubsTemplate:
      return UnexpectedToken::Template;
    case TokenKind::RegExp: return UnexpectedToken::RegExp;
    case TokenKind::Await: case TokenKind::Enum: return UnexpectedToken::Reserved;
    case TokenKind::Let: case TokenKind::Static: case TokenKind::Yield:
    case TokenKind::Implements: case TokenKind::Interface: case TokenKind::Package:
    case TokenKind::Private: case TokenKind::Protected: case TokenKind::Public:
      return UnexpectedToken::StrictReserved;
    // V8 scans these contextual words as tokens of their own, which read as
    // themselves; it scans every other contextual word as an identifier.
    case TokenKind::Async: case TokenKind::Get: case TokenKind::Set:
    case TokenKind::Of:
#ifdef ENABLE_EXPLICIT_RESOURCE_MANAGEMENT
    case TokenKind::Using:
#endif
#ifdef ENABLE_DECORATORS
    case TokenKind::Accessor:
#endif
      return UnexpectedToken::Other;
    default: break;
  }
  if (kind == TokenKind::Name || kind == TokenKind::PrivateName ||
      js::frontend::TokenKindIsContextualKeyword(kind))
    return UnexpectedToken::Identifier;
  return UnexpectedToken::Other;
}
// V8 reports these engine diagnostics through ReportUnexpectedToken: a
// token helper's mismatch, an unexpected token, a reserved word or other
// token where a binding name belongs, an export outside a module's top
// level, and input after the end of a script, module or body.
bool NodeReportsUnexpectedToken(const JSErrorReport& report) {
  using Origin = JS::ParserDiagnostic::Origin;
  const auto& diagnostic = report.parserDiagnostic;
  if (!diagnostic.tokenLine ||
      diagnostic.actualToken >= uint16_t(js::frontend::TokenKind::Limit) ||
      diagnostic.actualToken == uint16_t(js::frontend::TokenKind::Eol))
    return false;
  switch (diagnostic.origin) {
    case Origin::TrailingInput: return true;
    case Origin::UnexpectedToken:
      return report.errorNumber == JSMSG_UNEXPECTED_TOKEN ||
             report.errorNumber == JSMSG_UNEXPECTED_TOKEN_NO_EXPECT ||
             report.errorNumber == JSMSG_INVALID_ID ||
             report.errorNumber == JSMSG_NO_VARIABLE_NAME ||
             report.errorNumber == JSMSG_EXPORT_DECL_AT_TOP_LEVEL;
    // V8 names the unterminated list or its own await rule for these.
    case Origin::TokenMismatch:
      return ReviewedTokenMismatch(report.errorNumber) &&
             report.errorNumber != JSMSG_PAREN_AFTER_ARGS &&
             report.errorNumber != JSMSG_FOR_AWAIT_OUTSIDE_ASYNC;
    default: return false;
  }
}
// True when the report's text is the engine's own format for its number
// filled with this argument. The wording of a few tokenizer errors depends
// on that argument, which the report does not otherwise keep.
bool NodeReportArgumentIs(const JSErrorReport& report, const char* argument) {
  const JSErrorFormatString* format = js::GetErrorMessage(nullptr, report.errorNumber);
  if (!format || format->argCount != 1 || !report.message()) return false;
  std::string text(format->format);
  const auto at = text.find("{0}");
  if (at == std::string::npos) return false;
  text.replace(at, 3, argument);
  return text == report.message().c_str();
}
// V8's words for source its scanner cannot read as a token, by the
// SpiderMonkey tokenizer error for the same source. V8 reads an unterminated
// template, like a template expression, to the end of input. Errors whose
// V8 wording depends on a fact the report does not carry keep the engine's
// words: a separator in a zero-prefixed number. NodeEscapeMessage has the
// escapes for which V8's words depend on the source line.
const char* NodeScannerMessage(const JSErrorReport& report) {
  switch (report.errorNumber) {
    case JSMSG_EOF_BEFORE_END_OF_LITERAL:
      if (NodeReportArgumentIs(report, "``"))
        return node_diagnostics::UnexpectedTokenMessage(UnexpectedToken::EndOfInput, false);
      if (NodeReportArgumentIs(report, "''") || NodeReportArgumentIs(report, "\"\""))
        return node_diagnostics::kInvalidOrUnexpectedToken;
      return nullptr;
    case JSMSG_EOL_BEFORE_END_OF_STRING:
    case JSMSG_UNTERMINATED_COMMENT:
    case JSMSG_ILLEGAL_CHARACTER:
    case JSMSG_MISSING_PRIVATE_NAME:
    case JSMSG_IDSTART_AFTER_NUMBER:
    case JSMSG_MISSING_EXPONENT:
    case JSMSG_BIGINT_INVALID_SYNTAX:
    case JSMSG_MISSING_HEXDIGITS:
    case JSMSG_MISSING_OCTAL_DIGITS:
    case JSMSG_MISSING_BINARY_DIGITS:
      return node_diagnostics::kInvalidOrUnexpectedToken;
    case JSMSG_UNTERMINATED_REGEXP: return node_diagnostics::kUnterminatedRegExp;
    case JSMSG_BAD_REGEXP_FLAG: return node_diagnostics::kMalformedRegExpFlags;
    case JSMSG_TEMPLSTR_UNTERM_EXPR: return node_diagnostics::kUnterminatedTemplateExpr;
    case JSMSG_NUMBER_END_WITH_UNDERSCORE: return node_diagnostics::kTrailingNumericSeparator;
    case JSMSG_NUMBER_MULTIPLE_ADJACENT_UNDERSCORES:
      return node_diagnostics::kContinuousNumericSeparator;
    case JSMSG_MALFORMED_ESCAPE:
      if (NodeReportArgumentIs(report, "hexadecimal"))
        return node_diagnostics::kInvalidHexEscapeSequence;
      if (NodeReportArgumentIs(report, "Unicode"))
        return node_diagnostics::kInvalidUnicodeEscapeSequence;
      return nullptr;
    case JSMSG_UNICODE_OVERFLOW:
      if (NodeReportArgumentIs(report, "escape sequence"))
        return node_diagnostics::kUndefinedUnicodeCodePoint;
      return nullptr;
    default: return nullptr;
  }
}
// The one word or name in the engine's own text of a report.
std::string NodeReportArgument(const JSErrorReport& report) {
  const JSErrorFormatString* format = js::GetErrorMessage(nullptr, report.errorNumber);
  if (!format || !report.message()) return {};
  const std::string text(format->format), message(report.message().c_str());
  const auto at = text.find("{0}");
  if (at == std::string::npos) return {};
  const std::string before = text.substr(0, at), after = text.substr(at + 3);
  if (message.size() < before.size() + after.size() ||
      message.compare(0, before.size(), before) ||
      message.compare(message.size() - after.size(), after.size(), after)) return {};
  return message.substr(before.size(), message.size() - before.size() - after.size());
}
// V8's words for source its parser refuses, by the SpiderMonkey error for the
// same source; {0} stands for NodeReportArgument. Where V8 decides by a fact
// that the report does not have, the engine's words stay: a label's name, the
// token after a missing ':' or name, and the kind of a method called constructor.
const char* NodeParserMessage(const JSErrorReport& report) {
  const auto& diagnostic = report.parserDiagnostic;
  switch (report.errorNumber) {
    // V8 names what it found instead. Only the end of input has no extent.
    case JSMSG_CURLY_IN_COMPOUND:
    case JSMSG_CURLY_AFTER_BODY:
    case JSMSG_MISSING_FORMAL:
    case JSMSG_MISSING_EXPR_AFTER_THROW:
    case JSMSG_NAME_AFTER_DOT:
      if (diagnostic.tokenLine && diagnostic.tokenLine == diagnostic.tokenEndLine &&
          diagnostic.tokenColumn == diagnostic.tokenEndColumn)
        return node_diagnostics::UnexpectedTokenMessage(UnexpectedToken::EndOfInput, false);
      return nullptr;
    case JSMSG_RESERVED_ID: {
      const auto word = NodeReportArgument(report);
      // Sloppy mode code refuses yield only in a generator.
      if (word == "yield" && !diagnostic.strict)
        return node_diagnostics::UnexpectedTokenMessage(UnexpectedToken::Identifier, false);
      return node_diagnostics::UnexpectedTokenMessage(
          word == "await" || word == "enum" ? UnexpectedToken::Reserved
                                            : UnexpectedToken::StrictReserved, true);
    }
    case JSMSG_FOR_AWAIT_OUTSIDE_ASYNC:
      return node_diagnostics::UnexpectedTokenMessage(UnexpectedToken::Reserved, false);
    case JSMSG_FORBIDDEN_AS_STATEMENT: {
      const auto what = NodeReportArgument(report);
      if (what == "lexical declarations") return node_diagnostics::kUnexpectedLexicalDeclaration;
      if (what == "function declarations")
        return diagnostic.strict ? node_diagnostics::kStrictFunction
                                 : node_diagnostics::kSloppyFunction;
      if (what == "generator declarations")
        return node_diagnostics::kGeneratorInSingleStatementContext;
      if (what == "async function declarations")
        return node_diagnostics::kAsyncFunctionInSingleStatementContext;
      return what == "classes" ? "Unexpected token 'class'" : nullptr;
    }
    case JSMSG_ACCESSOR_WRONG_ARGS:
      return report.message() && !std::strncmp(report.message().c_str(), "getter", 6)
                 ? node_diagnostics::kBadGetterArity : node_diagnostics::kBadSetterArity;
    case JSMSG_BAD_RETURN_OR_YIELD:
      return NodeReportArgumentIs(report, "return") ? node_diagnostics::kIllegalReturn : nullptr;
    case JSMSG_TOUGH_BREAK: return node_diagnostics::kIllegalBreak;
    case JSMSG_BAD_CONTINUE: return node_diagnostics::kNoIterationStatement;
    case JSMSG_LINE_BREAK_AFTER_THROW: return node_diagnostics::kNewlineAfterThrow;
    case JSMSG_CATCH_OR_FINALLY: return node_diagnostics::kNoCatchOrFinally;
    case JSMSG_TOO_MANY_DEFAULTS: return node_diagnostics::kMultipleDefaultsInSwitch;
    case JSMSG_UNNAMED_FUNCTION_STMT: return node_diagnostics::kMissingFunctionName;
    case JSMSG_BAD_LEFTSIDE_OF_ASS: return node_diagnostics::kInvalidLhsInAssignment;
    case JSMSG_BAD_FOR_LEFTSIDE: return node_diagnostics::kInvalidLhsInFor;
    case JSMSG_BAD_DESTRUCT_TARGET: return node_diagnostics::kInvalidDestructuringTarget;
    case JSMSG_OF_AFTER_FOR_LOOP_DECL: return node_diagnostics::kForOfLoopInitializer;
    case JSMSG_LEXICAL_DECL_DEFINES_LET: return node_diagnostics::kLetInLexicalBinding;
    // V8 refuses every labelled function in strict mode code alike.
    case JSMSG_GENERATOR_LABEL:
      return diagnostic.strict ? node_diagnostics::kStrictFunction
                               : node_diagnostics::kGeneratorInSingleStatementContext;
    case JSMSG_FUNCTION_LABEL: return node_diagnostics::kStrictFunction;
    case JSMSG_SLOPPY_FUNCTION_LABEL: return node_diagnostics::kSloppyFunction;
    case JSMSG_STRICT_NON_SIMPLE_PARAMS: return node_diagnostics::kIllegalUseStrict;
    case JSMSG_DUPLICATE_FORMAL:
    case JSMSG_BAD_DUP_ARGS: return node_diagnostics::kParamDupe;
    case JSMSG_PARAMETER_AFTER_REST: return node_diagnostics::kParamAfterRest;
    case JSMSG_REST_WITH_COMMA: return node_diagnostics::kElementAfterRest;
    case JSMSG_DUPLICATE_PROTO_PROPERTY: return node_diagnostics::kDuplicateProto;
    case JSMSG_DUPLICATE_CONSTRUCTOR: return node_diagnostics::kDuplicateConstructor;
    case JSMSG_MISSING_PRIVATE_DECL: return node_diagnostics::kInvalidPrivateFieldResolution;
    case JSMSG_BAD_SUPER:
    case JSMSG_BAD_SUPERCALL:
    case JSMSG_BAD_SUPERPROP: return node_diagnostics::kUnexpectedSuper;
    case JSMSG_BAD_NEWTARGET: return node_diagnostics::kUnexpectedNewTarget;
    case JSMSG_YIELD_IN_PARAMETER: return node_diagnostics::kYieldInParameter;
    case JSMSG_STRICT_CODE_WITH: return node_diagnostics::kStrictWith;
    case JSMSG_DEPRECATED_DELETE_OPERAND: return node_diagnostics::kStrictDelete;
    case JSMSG_BAD_STRICT_ASSIGN:
    case JSMSG_BAD_STRICT_ASSIGN_EVAL:
    case JSMSG_BAD_STRICT_ASSIGN_ARGUMENTS: return node_diagnostics::kStrictEvalArguments;
    case JSMSG_BAD_NEW_OPTIONAL: return node_diagnostics::kOptionalChainingNoNew;
    case JSMSG_BAD_OPTIONAL_TEMPLATE: return node_diagnostics::kOptionalChainingNoTemplate;
    case JSMSG_BAD_POW_LEFTSIDE: return node_diagnostics::kUnexpectedTokenUnaryExponentiation;
    default: return nullptr;
  }
}
// V8's words for a pattern that does not parse. The engine uses V8's parser,
// so each of its errors is one of V8's.
// https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/regexp/regexp-error.h
const char* NodeRegExpMessage(unsigned number) {
  switch (number) {
    case JSMSG_MISSING_PAREN: return "Unterminated group";
    case JSMSG_UNMATCHED_RIGHT_PAREN: return "Unmatched ')'";
    case JSMSG_ESCAPE_AT_END_OF_REGEXP: return "\\ at end of pattern";
    case JSMSG_INVALID_PROPERTY_NAME: return "Invalid property name";
    case JSMSG_INVALID_IDENTITY_ESCAPE: return "Invalid escape";
    case JSMSG_INVALID_DECIMAL_ESCAPE: return "Invalid decimal escape";
    case JSMSG_INVALID_UNICODE_ESCAPE: return "Invalid Unicode escape";
    case JSMSG_NOTHING_TO_REPEAT: return "Nothing to repeat";
    case JSMSG_RAW_BRACKET_IN_REGEXP: return "Lone quantifier brackets";
    case JSMSG_NUMBERS_OUT_OF_ORDER: return "numbers out of order in {} quantifier";
    case JSMSG_INCOMPLETE_QUANTIFIER: return "Incomplete quantifier";
    case JSMSG_INVALID_QUANTIFIER: return "Invalid quantifier";
    case JSMSG_INVALID_GROUP: return "Invalid group";
    case JSMSG_REPEATED_FLAG: return "Repeated flag in flag group";
    case JSMSG_INVALID_FLAG_GROUP: return "Invalid flag group";
    case JSMSG_MULTIPLE_FLAG_DASHES: return "Multiple dashes in flag group";
    case JSMSG_TOO_MANY_PARENS: return "Too many captures";
    case JSMSG_INVALID_CAPTURE_NAME: return "Invalid capture group name";
    case JSMSG_DUPLICATE_CAPTURE_NAME: return "Duplicate capture group name";
    case JSMSG_INVALID_NAMED_REF: return "Invalid named reference";
    case JSMSG_INVALID_NAMED_CAPTURE_REF: return "Invalid named capture referenced";
    case JSMSG_INVALID_CLASS_PROPERTY_NAME: return "Invalid property name in character class";
    case JSMSG_RANGE_WITH_CLASS_ESCAPE: return "Invalid character class";
    case JSMSG_UNTERM_CLASS: return "Unterminated character class";
    case JSMSG_BAD_CLASS_RANGE: return "Range out of order in character class";
    case JSMSG_INVALID_CLASS_SET_OP: return "Invalid set operation in character class";
    case JSMSG_INVALID_CHAR_IN_CLASS: return "Invalid character in character class";
    case JSMSG_NEGATED_CLASS_WITH_STR: return "Negated character class may contain strings";
    default: return nullptr;
  }
}
// V8's words for a number or an escape that strict mode code or a template may
// not have, and V8's extent for it. The engine has one error for an octal and a
// decimal with a leading zero, one for strict mode code and a template, and it
// stops at the digit that decides. The rest is in the report's own line. When
// the engine reports at a later "use strict", that line does not have the
// digits there, and the engine's words stay.
const char* NodeOctalMessage(JSErrorReport* report) {
  const unsigned number = report->errorNumber;
  const bool eightOrNine = number == JSMSG_DEPRECATED_EIGHT_OR_NINE_ESCAPE;
  if (number != JSMSG_DEPRECATED_OCTAL_LITERAL && number != JSMSG_DEPRECATED_OCTAL_ESCAPE &&
      !eightOrNine) return nullptr;
  if (!report->linebuf()) return nullptr;
  const std::u16string_view line(report->linebuf(), report->linebufLength());
  const size_t offset = report->tokenOffset();
  const auto isDigit = [&](size_t at, char16_t last) {
    return at < line.size() && line[at] >= u'0' && line[at] <= last;
  };
  auto& diagnostic = report->parserDiagnostic;
  size_t start, end;
  const char* message;
  if (number == JSMSG_DEPRECATED_OCTAL_LITERAL) {
    // The report is past the first digit after the zero.
    if (offset < 2 || line.size() < offset || line[offset - 2] != u'0' ||
        !isDigit(offset - 1, u'9') || diagnostic.tokenLine != report->lineno ||
        diagnostic.tokenColumn + 2 != report->column.oneOriginValue()) return nullptr;
    start = offset - 2;
    end = offset;
    while (isDigit(end, u'9')) ++end;
    const bool decimal = line.substr(start, end - start).find_first_of(u"89") != line.npos;
    if (decimal) {
      if (end < line.size() && line[end] == u'.') while (isDigit(++end, u'9')) {}
      if (end < line.size() && (line[end] | 0x20) == u'e') {
        size_t exponent = end + 1;
        if (exponent < line.size() && (line[exponent] == u'+' || line[exponent] == u'-')) ++exponent;
        while (isDigit(exponent, u'9')) end = ++exponent;
      }
    }
    message = decimal ? node_diagnostics::kStrictDecimalWithLeadingZero
                      : node_diagnostics::kStrictOctalLiteral;
  } else {
    // A template is reported at the escape, a string past its first digit.
    const bool inTemplate = !diagnostic.tokenLine;
    if (!inTemplate && offset < 2) return nullptr;
    const size_t escape = inTemplate ? offset : offset - 2;
    if (escape + 1 >= line.size() || line[escape] != u'\\') return nullptr;
    if (eightOrNine) {
      if (line[escape + 1] != u'8' && line[escape + 1] != u'9') return nullptr;
      start = escape;
      end = start + 1;
      message = inTemplate ? node_diagnostics::kTemplate8Or9Escape
                           : node_diagnostics::kStrict8Or9Escape;
    } else {
      if (!isDigit(escape + 1, u'7')) return nullptr;
      // V8's extent leaves out the last digit of the escape, of which the
      // value is at most 255.
      start = end = escape + 1;
      for (int value = line[start] - u'0'; end < start + 2 && isDigit(end + 1, u'7'); ++end) {
        value = value * 8 + (line[end + 1] - u'0');
        if (value > 255) break;
      }
      message = inTemplate ? node_diagnostics::kTemplateOctalLiteral
                           : node_diagnostics::kStrictOctalEscape;
    }
  }
  diagnostic.tokenLine = diagnostic.tokenEndLine = report->lineno;
  diagnostic.tokenColumn = uint32_t(report->column.oneOriginValue() + start - offset);
  diagnostic.tokenEndColumn = uint32_t(diagnostic.tokenColumn + end - start);
  return message;
}
// V8's words for an escape that is not part of a name, and for one that the
// end of input cuts off. The engine has one error for each and reports it at
// the backslash or at the end; the report's own line has the rest. V8 marks the
// name up to the end of the escape.
const char* NodeEscapeMessage(JSErrorReport* report) {
  const bool cutOff = report->errorNumber == JSMSG_EOF_IN_ESCAPE_IN_LITERAL;
  if ((!cutOff && report->errorNumber != JSMSG_BAD_ESCAPE) || !report->linebuf()) return nullptr;
  const std::u16string_view line(report->linebuf(), report->linebufLength());
  const size_t escape = cutOff ? line.rfind(u'\\') : report->tokenOffset();
  if (escape >= line.size() || line[escape] != u'\\') return nullptr;
  const bool unicode = escape + 1 < line.size() && line[escape + 1] == u'u';
  if (cutOff) {
    if (unicode) return node_diagnostics::kInvalidUnicodeEscapeSequence;
    return NodeReportArgumentIs(*report, "``")
               ? node_diagnostics::UnexpectedTokenMessage(UnexpectedToken::EndOfInput, false)
               : node_diagnostics::kInvalidOrUnexpectedToken;
  }
  size_t start = escape, end = escape + 1;
  const char* message = node_diagnostics::kInvalidOrUnexpectedToken;
  if (unicode) {
    ++end;
    const bool braced = end < line.size() && line[end] == u'{';
    if (braced) ++end;
    const size_t digits = end;
    uint32_t codePoint = 0;
    while (end < line.size() && mozilla::IsAsciiHexDigit(line[end]) && (braced || end < digits + 4) &&
           codePoint <= 0x10FFFF)
      codePoint = codePoint * 16 + mozilla::AsciiAlphanumericToNumber(line[end++]);
    if (codePoint > 0x10FFFF) {
      message = node_diagnostics::kUndefinedUnicodeCodePoint;
    } else if (braced ? end == digits || end >= line.size() || line[end] != u'}'
                      : end != digits + 4) {
      return node_diagnostics::kInvalidUnicodeEscapeSequence;
    } else if (braced) {
      ++end;
    }
  }
  if (message == node_diagnostics::kInvalidOrUnexpectedToken)
    while (start && js::unicode::IsIdentifierPart(line[start - 1])) --start;
  auto& diagnostic = report->parserDiagnostic;
  diagnostic.tokenLine = diagnostic.tokenEndLine = report->lineno;
  diagnostic.tokenColumn = uint32_t(report->column.oneOriginValue() + start - escape);
  diagnostic.tokenEndColumn = uint32_t(diagnostic.tokenColumn + end - start);
  return message;
}
// V8's extent for an error that the engine reports with none: at a character it
// refuses, or at a token that the parser is already past. The report then has the
// start, and its line has the text.
void SetNodeEarlierTokenExtent(JSErrorReport* report) {
  auto& diagnostic = report->parserDiagnostic;
  if (!report->linebuf()) return;
  const std::u16string_view line(report->linebuf(), report->linebufLength());
  const size_t offset = report->tokenOffset();
  size_t start = offset, end = offset;
  const auto isWord = [](char16_t unit) {
    return (unit >= u'0' && unit <= u'9') || ((unit | 0x20) >= u'a' && (unit | 0x20) <= u'z') ||
           unit == u'_' || unit == u'$';
  };
  switch (report->errorNumber) {
    case JSMSG_BAD_STRICT_ASSIGN:
    case JSMSG_BAD_STRICT_ASSIGN_EVAL:
    case JSMSG_BAD_STRICT_ASSIGN_ARGUMENTS:
    case JSMSG_LEXICAL_DECL_DEFINES_LET: {
      if (diagnostic.tokenLine) return;
      // A name spelled with escapes keeps the engine's report.
      while (end < line.size() && isWord(line[end])) ++end;
      const auto name = line.substr(start, end - start);
      if (name != u"eval" && name != u"arguments" && name != u"let") return;
      break;
    }
    case JSMSG_GENERATOR_LABEL:
    case JSMSG_FORBIDDEN_AS_STATEMENT: {
      // The engine reports a generator at `function`, and V8 at its star.
      constexpr std::u16string_view keyword = u"function";
      if (diagnostic.strict || line.substr(std::min(offset, line.size())).substr(0, keyword.size()) != keyword) return;
      start = offset + keyword.size();
      while (start < line.size() && (line[start] == u' ' || line[start] == u'\t')) ++start;
      if (start == line.size() || line[start] != u'*') return;
      end = start + 1;
      break;
    }
    case JSMSG_ILLEGAL_CHARACTER:
      // The engine stops before the character, so its extent for it is empty.
      // V8 marks the character, though not always one outside ASCII; a mark
      // there does no harm.
      if (offset >= line.size()) return;
      end = start + 1;
      break;
    default: return;
  }
  diagnostic.tokenLine = diagnostic.tokenEndLine = report->lineno;
  diagnostic.tokenColumn = uint32_t(report->column.oneOriginValue() + start - offset);
  diagnostic.tokenEndColumn = uint32_t(diagnostic.tokenColumn + end - start);
}
// V8's words for an operand that ++ or -- cannot change. SpiderMonkey reads the
// operand of a prefix operator as a name or a call, and reports an unexpected
// token at an operator such as the third dash of ----x. V8 reads any unary
// expression and then refuses it. An operand of another form has one engine
// error for both operators. The report's own line tells the cases apart; where
// it cannot, the engine's words stay.
const char* NodeUpdateOperandMessage(JSErrorReport* report) {
  using js::frontend::TokenKind;
  const bool unexpected = NodeReportsUnexpectedToken(*report);
  if (!report->linebuf() || (!unexpected && report->errorNumber != JSMSG_BAD_INCOP_OPERAND))
    return nullptr;
  auto& diagnostic = report->parserDiagnostic;
  const std::u16string_view line(report->linebuf(), report->linebufLength());
  const uint32_t column = report->column.oneOriginValue();
  size_t offset = report->tokenOffset();
  if (unexpected) {
    switch (TokenKind(diagnostic.actualToken)) {
      case TokenKind::Inc: case TokenKind::Dec: case TokenKind::Add: case TokenKind::Sub:
      case TokenKind::Not: case TokenKind::BitNot: case TokenKind::TypeOf:
      case TokenKind::Void: case TokenKind::Delete: break;
      default: return nullptr;
    }
    if (diagnostic.tokenLine != report->lineno) return nullptr;
    offset += diagnostic.tokenColumn - column;
  }
  if (offset >= line.size()) return nullptr;
  const auto isSpace = [](char16_t unit) { return unit == u' ' || unit == u'\t'; };
  const auto isUpdate = [&line](size_t at) {
    return at + 1 < line.size() && (line[at] == u'+' || line[at] == u'-') && line[at] == line[at + 1];
  };
  // The scanner pairs a run of one sign from its left, so ++ ends an even run.
  size_t end = offset;
  while (end && isSpace(line[end - 1])) --end;
  size_t run = end;
  while (run && (line[run - 1] == u'+' || line[run - 1] == u'-') && line[run - 1] == line[end - 1])
    --run;
  const bool prefix = end != run && (end - run) % 2 == 0;
  if (!unexpected) {
    if (prefix) return node_diagnostics::kInvalidLhsInPrefixOp;
    for (size_t at = offset; at < line.size(); ++at)
      if (isUpdate(at)) return node_diagnostics::kInvalidLhsInPostfixOp;
    return nullptr;
  }
  if (!prefix) return nullptr;
  // After an operand, ++ is a postfix operator and the token is unexpected.
  while (run && isSpace(line[run - 1])) --run;
  constexpr std::u16string_view operandEnds = u")]}\"'`";
  if (run && (js::unicode::IsIdentifierPart(line[run - 1]) ||
              operandEnds.find(line[run - 1]) != std::u16string_view::npos)) return nullptr;
  // V8 names the innermost operator that has no reference to change, and marks
  // its operand.
  constexpr std::u16string_view words[] = {u"typeof", u"void", u"delete"};
  constexpr size_t none = std::u16string_view::npos;
  size_t at = offset, operand = offset, inner = none;
  bool unary = false;
  while (true) {
    while (at < line.size() && isSpace(line[at])) ++at;
    if (at == line.size()) return nullptr;
    if (operand == none) operand = at;
    if (isUpdate(at)) {
      inner = at;
      at += 2;
      operand = none;
      unary = false;
      continue;
    }
    size_t length = std::u16string_view(u"+-!~").find(line[at]) != none;
    for (const auto word : words)
      if (line.substr(at, word.size()) == word &&
          (at + word.size() == line.size() || !js::unicode::IsIdentifierPart(line[at + word.size()])))
        length = word.size();
    if (!length) break;
    unary = true;
    at += length;
  }
  // Without the start of an operand, V8 names what it found there instead.
  const bool word = js::unicode::IsIdentifierPart(line[at]);
  if (!word && std::u16string_view(u"([{\"'`/").find(line[at]) == none) return nullptr;
  // The inner operator can change a name, so the outer one is at fault.
  if (inner != none && !unary && word && !mozilla::IsAsciiDigit(line[at])) operand = inner;
  do ++at;
  while (word && at < line.size() && (js::unicode::IsIdentifierPart(line[at]) || line[at] == u'.'));
  diagnostic.tokenEndLine = diagnostic.tokenLine;
  diagnostic.tokenColumn = uint32_t(column + operand - report->tokenOffset());
  diagnostic.tokenEndColumn = uint32_t(diagnostic.tokenColumn + at - operand);
  return node_diagnostics::kInvalidLhsInPrefixOp;
}
// Restate a compiler error as V8 does, at the token V8 names: SpiderMonkey
// reports a lookahead failure at the token before it, and a body closed early
// at the token after the body. The diagnostic's own token extent gives V8's
// position; the line of context is kept only while it still holds that token.
// A tokenizer error takes V8's words at the engine's position. An invalid
// pattern is named with its flags, at its literal if it has one. Other
// reports keep the engine's words and position.
bool FormatNodeCompileError(JSContext* cx, JSErrorReport* report) {
  using Origin = JS::ParserDiagnostic::Origin;
  auto& diagnostic = report->parserDiagnostic;
  std::string message;
  try {
    const auto fill = [](const char* format, const char* argument) {
      std::string text(format);
      const auto at = text.find("{0}");
      if (at != std::string::npos) text.replace(at, 3, argument);
      return text;
    };
    // A private name used twice has its own number in the engine.
    if ((report->errorNumber == JSMSG_REDECLARED_VAR ||
         report->errorNumber == JSMSG_MISMATCHED_PLACEMENT) &&
        diagnostic.origin == Origin::Redeclaration &&
        diagnostic.identifier) {
      message = fill(node_diagnostics::kRedeclaration, diagnostic.identifier);
    } else if (diagnostic.origin == Origin::RegularExpression) {
      const char* reason = NodeRegExpMessage(report->errorNumber);
      if (!reason) return true;
      message = std::string("Invalid regular expression: /") + diagnostic.word + "/" +
                diagnostic.identifier + ": " + reason;
    } else if (const char* update = NodeUpdateOperandMessage(report)) {
      message = update;
    } else if (NodeReportsUnexpectedToken(*report)) {
      const auto token = NodeUnexpectedToken(diagnostic);
      std::string text;
      if (diagnostic.word) {
        text = diagnostic.word;
      } else {
        text = js::frontend::TokenKindToDesc(
            js::frontend::TokenKind(diagnostic.actualToken));
        if (text.size() > 2 && text.front() == '\'' && text.back() == '\'')
          text = text.substr(1, text.size() - 2);
      }
      message = fill(node_diagnostics::UnexpectedTokenMessage(token, diagnostic.strict),
                     text.c_str());
    } else if (const char* octal = NodeOctalMessage(report)) {
      message = octal;
    } else if (const char* escape = NodeEscapeMessage(report)) {
      message = escape;
    } else if (const char* scanner = NodeScannerMessage(*report)) {
      message = scanner;
      SetNodeEarlierTokenExtent(report);
    } else if (const char* parser = NodeParserMessage(*report)) {
      message = fill(parser, NodeReportArgument(*report).c_str());
      // V8 reports this one at `function`, whether or not a star follows.
      if (parser != node_diagnostics::kSloppyFunction) SetNodeEarlierTokenExtent(report);
    } else {
      return true;
    }
  } catch (const std::bad_alloc&) {
    JS_ReportOutOfMemory(cx);
    return false;
  }
  JS::UniqueChars owned(js_pod_malloc<char>(message.size() + 1));
  if (!owned) {
    JS_ReportOutOfMemory(cx);
    return false;
  }
  std::memcpy(owned.get(), message.c_str(), message.size() + 1);
  report->replaceOwnedMessage(owned.release());
  // The engine's line of context for a pattern is the pattern, not the source.
  if (diagnostic.origin == Origin::RegularExpression) report->clearLinebuf();
  // V8's scanner stops at the start of a literal it cannot read to its end.
  if (diagnostic.tokenLine && (report->errorNumber == JSMSG_UNTERMINATED_REGEXP ||
                               report->errorNumber == JSMSG_BAD_REGEXP_FLAG)) {
    diagnostic.tokenEndLine = diagnostic.tokenLine;
    diagnostic.tokenEndColumn = diagnostic.tokenColumn + 1;
  }
  if (diagnostic.tokenLine) {
    const int64_t shift = int64_t(diagnostic.tokenColumn) -
                          int64_t(report->column.oneOriginValue());
    const int64_t offset = int64_t(report->tokenOffset()) + shift;
    if (report->linebuf() && diagnostic.tokenLine == report->lineno &&
        offset >= 0 && uint64_t(offset) <= report->linebufLength()) {
      // Same buffer and ownership; only the token's place within it moves.
      report->initBorrowedLinebuf(report->linebuf(), report->linebufLength(),
                                  size_t(offset));
    } else {
      report->clearLinebuf();
    }
    report->lineno = diagnostic.tokenLine;
    report->column = JS::ColumnNumberOneOrigin(diagnostic.tokenColumn);
  }
  return true;
}

JSString* FormatNodeModuleResolutionError(JSContext* cx, unsigned number,
                                          JS::HandleString specifier,
                                          JS::HandleString binding) {
  js::JSStringBuilder message(cx);
  if (number == JSMSG_MODULE_CIRCULAR_IMPORT) {
    if (!message.append("Detected cycle while resolving name '") ||
        !message.append(binding) || !message.append("' in '") ||
        !message.append(specifier) || !message.append("'")) return nullptr;
    return message.finishString();
  }

  if (!message.append("The requested module '") ||
      !message.append(specifier)) return nullptr;
  if (number == JSMSG_MODULE_NO_EXPORT) {
    if (!message.append("' does not provide an export named '")) return nullptr;
  } else {
    CHECK_EQ(number, JSMSG_MODULE_AMBIGUOUS);
    if (!message.append("' contains conflicting star exports for name '")) return nullptr;
  }
  if (!message.append(binding) || !message.append("'")) return nullptr;
  return message.finishString();
}


bool FormatNodeModuleResolutionDiagnostic(JSContext* cx, JSErrorReport* report,
                                          JS::HandleScript script,
                                          JS::HandleString specifier,
                                          JS::HandleString binding,
                                          JS::MutableHandleString message) {
  message.set(FormatNodeModuleResolutionError(cx, report->errorNumber, specifier, binding));
  if (!message) return false;
  if (!script) return true;

  // The failing module can be a transitive dependency. Use the script that
  // owns the failed binding and the parser's recorded line.
  JS::RootedString sourceLine(cx, NativeSourceLine(cx, script->scriptSource(), report->lineno));
  if (!sourceLine) return !JS_IsExceptionPending(cx);
  auto characters = JS_CopyStringCharsZ(cx, sourceLine);
  if (!characters) return false;
  const size_t length = JS_GetStringLength(sourceLine);
  const size_t offset = std::min(length, size_t(report->column.oneOriginValue() - 1));
  report->initOwnedLinebuf(characters.release(), length, offset);
  return true;
}

// Own all storage borrowed by CompileOptions/SourceText across compilation.
// The same origin and source conversion serves scripts, modules and functions.
struct NativeCompilationInput {
  JS::CompileOptions options;
  JS::UniqueChars filename;
  JS::UniqueTwoByteChars mapChars;
  JS::RootedString text;
  JS::AutoStableStringChars chars;
  JS::SourceText<char16_t> input;
  explicit NativeCompilationInput(JSContext* cx):options(NativeCompilationContext(cx)),text(cx),chars(cx){}
  // V8 accepts any signed 32-bit offset; SpiderMonkey needs a positive line
  // and column that leave room for every position in the source, including a
  // function's generated signature. An offset that fits is used as is, so
  // engine positions already match. Otherwise compile at line 1, column 1.
  // The script record keeps the caller's offsets, and
  // MapNativeSourcePosition reports positions through them.
  void setPhysicalOrigin(const ScriptOrigin& origin,uint64_t wrapperLength=0){
    const uint64_t extent=JS_GetStringLength(text)+wrapperLength;
    const auto position=[extent](int offset,uint32_t limit)->uint32_t{
      if(offset<0||uint64_t(offset)+1+extent>=limit)return 1;
      return uint32_t(offset)+1;
    };
    options.setFileAndLine(filename?filename.get():"",position(origin.LineOffset(),INT32_MAX))
        .setColumn(JS::ColumnNumberOneOrigin(
            position(origin.ColumnOffset(),JS::LimitedColumnNumberOneOrigin::Limit)));
  }
  bool init(Frame& frame,ScriptCompiler::Source& source,
      ScriptCompiler::CompileOptions flags,bool module){
  CHECK(!source.NativeSourceString().IsEmpty());
  if(uint32_t(flags)&~uint32_t(ScriptCompiler::kConsumeCodeCache|ScriptCompiler::kEagerCompile)){
    JS_ReportErrorASCII(frame.cx,"Native compiler hint consumption is not connected");return false;
  }
  const auto& origin=source.NativeOrigin();
  auto name=origin.ResourceName();
  if(!name.IsEmpty()&&!name->IsUndefined()){
    CHECK(name->IsString());JS::RootedValue nameValue(frame.cx,Input(name));
    if(!JS_WrapValue(frame.cx,&nameValue))return false;
    JS::RootedString text(frame.cx,nameValue.toString());
    JS::AutoStableStringChars nameChars(frame.cx);if(!nameChars.initTwoByte(frame.cx,text))return false;
    for(size_t i=0;i<JS_GetStringLength(text);++i)if(!nameChars.twoByteChars()[i]){
      JS_ReportErrorASCII(frame.cx,"Native embedded-NUL compilation resource mapping is not connected");return false;
    }
    filename=JS_EncodeStringToUTF8(frame.cx,text);if(!filename)return false;
  }
  options.parserErrorFormat = module ? NodeParserErrorFormat<true> : NodeParserErrorFormat<false>;
  if(module)options.setModule();
  if(uint32_t(flags)&uint32_t(ScriptCompiler::kEagerCompile))options.setForceFullParse();
  auto map=origin.SourceMapUrl();
  if(!map.IsEmpty()&&map->IsString()){
    JS::RootedValue mapValue(frame.cx,Input(map));if(!JS_WrapValue(frame.cx,&mapValue))return false;
    JS::RootedString value(frame.cx,mapValue.toString());
    if(JS_GetStringLength(value)){
      JS::AutoStableStringChars characters(frame.cx);if(!characters.initTwoByte(frame.cx,value))return false;
      for(size_t index=0;index<JS_GetStringLength(value);++index)if(!characters.twoByteChars()[index]){
        JS_ReportErrorASCII(frame.cx,"Native embedded-NUL source-map mapping is not connected");return false;
      }
      mapChars=JS_CopyStringCharsZ(frame.cx,value);if(!mapChars)return false;
      options.setSourceMapURL(mapChars.get());
    }
  }
  JS::RootedValue sourceValue(frame.cx,Input(source.NativeSourceString()));
  if(!JS_WrapValue(frame.cx,&sourceValue))return false;
  text = sourceValue.toString();
  if(!chars.initTwoByte(frame.cx,text))return false;
  if(!input.init(frame.cx,chars.twoByteChars(),JS_GetStringLength(text),JS::SourceOwnership::Borrowed))return false;
  setPhysicalOrigin(origin);
  return true;
  }
};
struct NativeCachedStencil {
  RefPtr<JS::Stencil> stencil;
  bool failed=false;
};
NativeCachedStencil ReadNativeStencilCache(Frame& frame,ScriptCompiler::Source& source,
    NativeCompilationInput& compilation,ScriptCompiler::CompileOptions flags,
    kandelo::node::cache::Kind kind,uint64_t parameters=0,bool nonSyntactic=false){
  using namespace kandelo::node::cache;
  if(!(uint32_t(flags)&uint32_t(ScriptCompiler::kConsumeCodeCache)))return {};
  auto* cache=source.NativeCachedData();CHECK(cache);cache->rejected=false;
  auto reject=[&]()->NativeCachedStencil{cache->rejected=true;return {};};
  if(cache->length<0||Validate(cache->data,size_t(cache->length),kIdentity,kVersionTag)!=Check::Success)return reject();
  Fingerprint text;text.Text(compilation.chars.twoByteChars(),JS_GetStringLength(compilation.text));
  if(Read32(cache->data+80)!=uint32_t(kind)||Read64(cache->data+88)!=text.value||
      Read64(cache->data+96)!=parameters||bool(Read32(cache->data+108))!=nonSyntactic)return reject();
  // Source owns CachedData. Decode from an aligned temporary and explicitly
  // forbid borrowed/pinned output so freeing either input cannot dangle code.
  JS::TranscodeBuffer aligned;
  if(!aligned.append(cache->data+kHeaderSize,size_t(cache->length)-kHeaderSize)){
    JS_ReportOutOfMemory(frame.cx);return {{},true};
  }
  JS::DecodeOptions options(compilation.options);options.borrowBuffer=false;options.usePinnedBytecode=false;
  JS::Stencil* raw=nullptr;
  auto result=JS::DecodeStencil(frame.cx,options,JS::TranscodeRange(aligned.begin(),aligned.length()),&raw);
  RefPtr<JS::Stencil> decoded=already_AddRefed<JS::Stencil>(raw);
  if(result!=JS::TranscodeResult::Ok){
    if(result==JS::TranscodeResult::Throw||JS_IsExceptionPending(frame.cx)||frame.cx->isNativeExecutionTerminating())return {{},true};
    return reject();
  }
  CHECK(decoded&&!JS::StencilIsBorrowed(decoded));
  auto* initial=decoded->getInitial();
  if(initial->scriptData.empty()||initial->isModule()!=(kind==Kind::Module)||
      initial->scriptData[0].isFunction()!=(kind==Kind::Function))return reject();
  decoded=decoded_origin::RebaseDecodedStencilOrigin(frame.cx,decoded.forget(),compilation.options);
  if(!decoded)return {{},true};
  return {std::move(decoded),false};
}
RefPtr<JS::Stencil> CompileNativeStencil(Frame& frame,ScriptCompiler::Source& source,
    ScriptCompiler::CompileOptions flags,bool module){
  NativeCompilationInput compilation(frame.cx);
  if(!compilation.init(frame,source,flags,module))return nullptr;
  auto cache=ReadNativeStencilCache(frame,source,compilation,flags,
      module?kandelo::node::cache::Kind::Module:kandelo::node::cache::Kind::Script);
  if(cache.failed)return nullptr;
  if(cache.stencil)return std::move(cache.stencil);
  RefPtr<JS::Stencil> stencil=module?JS::CompileModuleScriptToStencil(frame.cx,compilation.options,compilation.input)
                     :JS::CompileGlobalScriptToStencil(frame.cx,compilation.options,compilation.input);
  if(!stencil)RecordNativeCompilationFailure(frame,source,compilation.options);
  return stencil;
}
Local<Value> SourceComment(JSObject* record,bool sourceMap){
  auto& frame=*Frame::current;auto* source=StencilSource(record);
  const char16_t* text=sourceMap?(source->hasSourceMapURL()?source->sourceMapURL():nullptr)
                              :(source->hasDisplayURL()?source->displayURL():nullptr);
  if(!text)return Undefined(&frame.state->isolate);
  JS::RootedString string(frame.cx,JS_NewUCStringCopyZ(frame.cx,text));if(!string)return {};
  JS::RootedValue value(frame.cx,JS::StringValue(string));return frame.OwnValue(value);
}
Location NativeSourceLocation(JSObject* record,int offset){
  auto& frame=*Frame::current;CHECK_GE(offset,0);JSAutoRealm home(frame.cx,record);
  JS::RootedString text(frame.cx,JS::GetReservedSlot(record,ScriptText).toString());
  CHECK_LE(size_t(offset),JS_GetStringLength(text));
  JS::AutoStableStringChars chars(frame.cx);CHECK(chars.initTwoByte(frame.cx,text));
  int64_t line=ScriptInfoFor(record).line,column=ScriptInfoFor(record).column;
  kandelo::node::AdvanceSourceCoordinates(chars.twoByteChars(),size_t(offset),&line,&column,int64_t{0});
  return {kandelo::node::NativeSourceApiCoordinate(line),kandelo::node::NativeSourceApiCoordinate(column)};
}
bool EvaluateNativeSynthetic(JSContext* cx,JS::HandleObject module,JS::HandleValue privateValue){
  auto state=ReadNativeEngineState(cx);if(!state)return false;
  NativeCallbackEntry entry(*state);JS::RootedObject global(cx,JS::CurrentGlobalOrNull(cx));
  Frame frame(cx,global,state);CHECK(privateValue.isObject());
  auto callback=ScriptInfoFor(&privateValue.toObject()).evaluation;CHECK(callback);
  JS::RootedValue value(cx,JS::ObjectValue(*module));Local<Value> result;
  if(!callback(state->isolate.GetCurrentContext(),frame.Own<Module>(value)).ToLocal(&result))return false;
  // Node's original callback returns its settled Promise. SpiderMonkey owns
  // the genuine module evaluation promise and records callback failures itself.
  return !JS_IsExceptionPending(cx)&&!cx->isNativeExecutionTerminating();
}
struct NativeModuleLoadScope {
  JSContext* cx;Module::ResolveModuleByIndexCallback module;
  Module::ResolveSourceByIndexCallback source;
  Module::ResolveModuleCallback legacyModule=nullptr;
  Module::ResolveSourceCallback legacySource=nullptr;
  NativeModuleLoadScope* previous;
  inline static thread_local NativeModuleLoadScope* current=nullptr;
  NativeModuleLoadScope(JSContext* context,Module::ResolveModuleByIndexCallback m,Module::ResolveSourceByIndexCallback s)
      :cx(context),module(m),source(s),previous(current){current=this;}
  NativeModuleLoadScope(JSContext* context,Module::ResolveModuleCallback m,Module::ResolveSourceCallback s)
      :cx(context),module(nullptr),source(nullptr),legacyModule(m),legacySource(s),previous(current){current=this;}
  ~NativeModuleLoadScope(){CHECK(current==this);current=previous;}
};
bool NativeModuleLoad(JSContext* cx,JS::HandleScript script,JS::HandleObject request,
    JS::HandleValue hostDefined,JS::HandleValue payload,uint32_t line,JS::ColumnNumberOneOrigin column){
  auto state=ReadNativeEngineState(cx);if(!state)return false;
  JS::RootedObject referrer(cx,script&&script->isModule()?JS::GetModuleObject(script):nullptr);
  JS::RootedValue origin(cx,referrer?JS::GetModulePrivate(referrer):JS::UndefinedValue());
  if(!origin.isObject()||JS::GetClass(&origin.toObject())!=&nativeScriptClass){
    if(state->previousModuleLoad)return state->previousModuleLoad(cx,script,request,hostDefined,payload,line,column);
    JS_ReportErrorASCII(cx,"Module request has no native loader owner");return false;
  }
  auto* scope=NativeModuleLoadScope::current;
  if(!scope){JS_ReportErrorASCII(cx,"Native dynamic module loading is not connected");return false;}
  CHECK(scope->cx==cx&&(scope->module||scope->legacyModule));
  auto& requests=referrer->as<js::ModuleObject>();size_t index=0;
  for(;index<requests.requestedModules().size();++index)
    if(requests.requestedModules()[index].moduleRequest()==request)break;
  CHECK_LT(index,requests.requestedModules().size());
  NativeCallbackEntry entry(*state);JS::RootedObject global(cx,JS::CurrentGlobalOrNull(cx));Frame frame(cx,global,state);
  JS::RootedValue referrerValue(cx,JS::ObjectValue(*referrer));
  auto nativeReferrer=frame.Own<Module>(referrerValue);
  if(JS::ModuleRequestIsSourcePhase(cx,request)){
    if(scope->source){
      Local<Object> source;
      if(!scope->source(state->isolate.GetCurrentContext(),index,nativeReferrer).ToLocal(&source))return false;
    }
    JS_ReportErrorASCII(cx,"Guest module-source execution is unavailable in the initial profile");return false;
  }
  Local<Module> resolved;
  if(scope->module){
    if(!scope->module(state->isolate.GetCurrentContext(),index,nativeReferrer).ToLocal(&resolved))return false;
  }else{
    auto requestData=nativeReferrer->GetModuleRequests()->Get(int(index)).As<ModuleRequest>();
    auto attributes=requestData->GetImportAttributes();if(attributes.IsEmpty())return false;
    if(!scope->legacyModule(state->isolate.GetCurrentContext(),requestData->GetSpecifier(),attributes,nativeReferrer).ToLocal(&resolved))return false;
  }
  JS::RootedObject result(cx,ModuleObjectFor(*resolved.operator->()));
  return JS::FinishLoadingImportedModule(cx,script,request,payload,result,false);
}
bool NativeModuleLoaded(JSContext*,JS::HandleValue result){
  CHECK(result.isObject());JS::SetReservedSlot(&result.toObject(),0,JS::Int32Value(1));return true;
}
bool NativeModuleRejected(JSContext*,JS::HandleValue result,JS::HandleValue error){
  CHECK(result.isObject());JS::SetReservedSlot(&result.toObject(),0,JS::Int32Value(2));
  JS::SetReservedSlot(&result.toObject(),1,error);return true;
}
bool OwnsNativeDynamicImportReferrer(JS::HandleValue input){
  if(input.isObject()&&JS::GetClass(js::UncheckedUnwrapWithoutExpose(&input.toObject()))==&nativeScriptClass)return true;
  auto found = nativeEngineOwners.find(js::TlsContext.get());
  if (found == nativeEngineOwners.end()) return false;
  const auto& state = *found->second;
  // An undefined private is a realm referrer; see ImportNativeModuleValue.
  if (input.isUndefined() &&
      (state.importModuleDynamically || state.importModuleWithPhaseDynamically))
    return true;
  return state.previousDynamicOwner && state.previousDynamicOwner(input);
}
bool PopulateNativeImportMeta(JSContext* cx,JS::HandleObject module,JS::HandleObject meta){
  auto state=ReadNativeEngineState(cx);if(!state)return false;
  JS::RootedValue origin(cx,JS::GetModulePrivate(module));
  if(!origin.isObject()||JS::GetClass(&origin.toObject())!=&nativeScriptClass)
    return !state->previousModuleMetadata||state->previousModuleMetadata(cx,module,meta);
  if(!state->initializeImportMeta){JS_ReportErrorASCII(cx,"Native import.meta callback is not installed");return false;}
  NativeCallbackEntry entry(*state);JS::RootedObject global(cx,JS::CurrentGlobalOrNull(cx));Frame frame(cx,global,state);
  JS::RootedValue moduleValue(cx,JS::ObjectValue(*module)),metaValue(cx,JS::ObjectValue(*meta));
  state->initializeImportMeta(state->isolate.GetCurrentContext(),frame.Own<Module>(moduleValue),frame.Own<Object>(metaValue));
  return !JS_IsExceptionPending(cx)&&!cx->isNativeExecutionTerminating();
}
Local<Data> NativeHostDefinedOptions(Frame& frame,JS::HandleObject record){
  auto& info=ScriptInfoFor(record);
  if(!info.hostFactory){
    JS::RootedObject array(frame.cx,NewNativeDataArray(frame,0));if(!array)return {};
    JSAutoRealm home(frame.cx,record);JS::RootedValue value(frame.cx,JS::ObjectValue(*array));
    if(!JS_WrapValue(frame.cx,&value))return {};
    JS::SetReservedSlot(record,ScriptHost,value);info.hostFactory=&CloneWrapper<PrimitiveArray>;
  }
  JS::RootedValue value(frame.cx,JS::GetReservedSlot(record,ScriptHost));
  if(value.isObject()){
    JS::RootedObject object(frame.cx,UnwrapObject(frame.cx,value));if(!object)return {};value.setObject(*object);
  }
  auto root=info.hostFactory(&frame.state->isolate,std::make_unique<Cell>(frame.cx,value));auto* pointer=root.get();
  frame.roots.push_back(std::move(root));return Local<Data>(pointer);
}
Local<FixedArray> DynamicImportAttributes(Frame& frame,JS::HandleObject request){
  JSAutoRealm home(frame.cx,request);
  CHECK_LE(request->as<js::ModuleRequestObject>().attributes().length(),size_t(INT_MAX/2));
  const auto count=request->as<js::ModuleRequestObject>().attributes().length();
  JS::RootedObject array(frame.cx,NewNativeDataArray(frame,int(count*2)));if(!array)return {};
  for(size_t index=0;index<count;++index){
    // Reacquire through the rooted request after allocations; atom/string
    // pointers are rooted before value construction can trigger collection.
    const auto& attribute=request->as<js::ModuleRequestObject>().attributes()[index];
    JS::RootedValue key(frame.cx,JS::StringValue(attribute.key()));
    JS::RootedValue value(frame.cx,JS::StringValue(attribute.value()));
    if(!WriteNativeDataArray(frame,array,int(index*2),frame.Own<String>(key))||
       !WriteNativeDataArray(frame,array,int(index*2+1),frame.Own<String>(value)))return {};
  }
  JS::RootedValue value(frame.cx,JS::ObjectValue(*array));return frame.Own<FixedArray>(value);
}
bool ImportNativeModuleValue(JSContext* cx,JS::HandleValue privateValue,JS::HandleObject request,JS::HandleObject promise){
  auto state=ReadNativeEngineState(cx);if(!state)return false;
  JS::RootedObject record(cx,privateValue.isObject()?UnwrapObject(cx,privateValue):nullptr);
  const bool realmReferrer = privateValue.isUndefined() &&
      !(state->previousDynamicOwner && state->previousDynamicOwner(privateValue));
  if (!realmReferrer && (!record || JS::GetClass(record) != &nativeScriptClass)) {
    CHECK(state->previousDynamicImport);
    return state->previousDynamicImport(cx, privateValue, request, promise);
  }
  NativeCallbackEntry entry(*state);JS::RootedObject global(cx,JS::CurrentGlobalOrNull(cx));Frame frame(cx,global,state);
  Local<Data> options;
  Local<Value> resource;
  if (realmReferrer) {
    // An import() with no active script or module (an indirect eval run as a
    // promise job) has the realm as its referrer. V8 still calls Node's
    // callback, with empty host-defined options and no resource name; Node
    // then uses the loader registered on the current context's global, or
    // rejects with ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING. The engine's stock
    // path knows neither, so the bridge takes the realm referrer the same way.
    JS::RootedObject empty(cx, NewNativeDataArray(frame, 0));
    if (!empty) return false;
    JS::RootedValue value(cx, JS::ObjectValue(*empty));
    options = frame.Own<FixedArray>(value);
    resource = Undefined(&state->isolate);
  } else {
    options = NativeHostDefinedOptions(frame, record);
    if (options.IsEmpty()) return false;
    resource = NativeScriptValue(record, ScriptResource);
    if (resource.IsEmpty()) return false;
  }
  auto attributes=DynamicImportAttributes(frame,request);if(attributes.IsEmpty())return false;
  JS::RootedString string(cx,JS::GetModuleRequestSpecifier(cx,request));if(!string)return false;
  JS::RootedValue specifier(cx,JS::StringValue(string));auto name=frame.Own<String>(specifier);
  const auto phase=JS::ModuleRequestIsSourcePhase(cx,request)?ModuleImportPhase::kSource:ModuleImportPhase::kEvaluation;
  MaybeLocal<Promise> result;
  if(phase==ModuleImportPhase::kSource&&state->importModuleWithPhaseDynamically)
    result=state->importModuleWithPhaseDynamically(state->isolate.GetCurrentContext(),options,resource,name,phase,attributes);
  else if(phase==ModuleImportPhase::kEvaluation&&state->importModuleDynamically)
    result=state->importModuleDynamically(state->isolate.GetCurrentContext(),options,resource,name,attributes);
  else {JS_ReportErrorASCII(cx,"Native dynamic import callback is not installed for this phase");return false;}
  Local<Promise> returned;if(!result.ToLocal(&returned))return false;
  JS::RootedValue value(cx,Input(returned));if(!JS_WrapValue(cx,&value))return false;
  return JS::FinishDynamicModuleImportWithValue(cx,value,promise);
}
void InstallNativeModuleLoad(State& state){
  if(state.moduleLoadHookInstalled)return;
  auto* runtime=JS_GetRuntime(state.cx);
  state.previousModuleLoad=JS::GetModuleLoadHook(runtime);
  state.previousModuleMetadata=JS::GetModuleMetadataHook(runtime);
  state.previousDynamicOwner=runtime->moduleDynamicImportValueOwner.ref();
  state.previousDynamicImport=runtime->moduleDynamicImportValueHook.ref();
  JS::SetModuleLoadHook(runtime,NativeModuleLoad);JS::SetModuleMetadataHook(runtime,PopulateNativeImportMeta);
  JS::SetModuleDynamicImportValueHook(runtime,OwnsNativeDynamicImportReferrer,ImportNativeModuleValue);
  state.moduleLoadHookInstalled=true;
}
}
static void RestoreNativeModuleHooks(State& state){
  if(!state.moduleLoadHookInstalled)return;
  CHECK(!NativeModuleLoadScope::current);
  CHECK(JS::GetModuleLoadHook(JS_GetRuntime(state.cx))==NativeModuleLoad);
  auto* runtime=JS_GetRuntime(state.cx);
  CHECK(JS::GetModuleMetadataHook(runtime)==PopulateNativeImportMeta);
  CHECK(runtime->moduleDynamicImportValueOwner.ref()==OwnsNativeDynamicImportReferrer);
  CHECK(runtime->moduleDynamicImportValueHook.ref()==ImportNativeModuleValue);
  JS::SetModuleLoadHook(runtime,state.previousModuleLoad);JS::SetModuleMetadataHook(runtime,state.previousModuleMetadata);
  JS::SetModuleDynamicImportValueHook(runtime,state.previousDynamicOwner,state.previousDynamicImport);
  state.previousModuleLoad=nullptr;state.previousModuleMetadata=nullptr;
  state.previousDynamicOwner=nullptr;state.previousDynamicImport=nullptr;
  state.initializeImportMeta=nullptr;state.importModuleDynamically=nullptr;state.importModuleWithPhaseDynamically=nullptr;
  state.moduleLoadHookInstalled=false;
}
void Isolate::SetHostInitializeImportMetaObjectCallback(HostInitializeImportMetaObjectCallback callback){
  auto state=owner.lock();CHECK(state&&state->cx==js::TlsContext.get());state->AssertForeground();
  state->initializeImportMeta=callback;InstallNativeModuleLoad(*state);
}
void Isolate::SetHostImportModuleDynamicallyCallback(HostImportModuleDynamicallyCallback callback){
  auto state=owner.lock();CHECK(state&&state->cx==js::TlsContext.get());state->AssertForeground();
  state->importModuleDynamically=callback;InstallNativeModuleLoad(*state);
}
void Isolate::SetHostImportModuleWithPhaseDynamicallyCallback(HostImportModuleWithPhaseDynamicallyCallback callback){
  auto state=owner.lock();CHECK(state&&state->cx==js::TlsContext.get());state->AssertForeground();
  state->importModuleWithPhaseDynamically=callback;InstallNativeModuleLoad(*state);
}
ScriptCompiler::CachedData::CachedData():CachedData(nullptr,0){}
ScriptCompiler::CachedData::CachedData(const uint8_t* bytes,int count,BufferPolicy policy)
  :data(bytes),length(count),rejected(false),buffer_policy(policy){CHECK_GE(length,0);CHECK(data||!length);}
ScriptCompiler::CachedData::~CachedData(){if(buffer_policy==BufferOwned)delete[] data;}
bool Data::IsModule()const{
  if(!cell().value.isObject())return false;CHECK(cell().context==js::TlsContext.get());
  return js::UncheckedUnwrapWithoutExpose(&cell().value.toObject())->is<js::ModuleObject>();
}
bool Data::IsModuleRequest()const{
  if(!cell().value.isObject())return false;CHECK(cell().context==js::TlsContext.get());
  return JS::GetClass(js::UncheckedUnwrapWithoutExpose(&cell().value.toObject()))==&nativeRequestClass;
}
MaybeLocal<Module> ScriptCompiler::CompileModule(Isolate* isolate,Source* source,CompileOptions flags,NoCacheReason){
  auto& frame=Current(isolate);NativeNoScriptEntry entry(frame);if(entry.Terminated())return {};
  CHECK(source->GetResourceOptions().IsModule());
  CHECK(JS::CurrentGlobalOrNull(frame.cx));auto stencil=CompileNativeStencil(frame,*source,flags,true);if(!stencil)return {};
  JS::RootedObject record(frame.cx,NewScriptRecord(frame,*source,stencil,flags));if(!record)return {};
  JS::RootedObject module(frame.cx,JS::InstantiateModuleStencil(frame.cx,JS::InstantiateOptions(),stencil));if(!module)return {};
  JS::SetModulePrivate(module,JS::ObjectValue(*record));InstallNativeModuleLoad(*frame.state);
  JS::RootedValue value(frame.cx,JS::ObjectValue(*module));return frame.Own<Module>(value);
}
Module::Status Module::GetStatus()const{
  JS::AutoCheckCannotGC noGc;auto* module=ModuleObjectFor(*this);
  if(module->hadEvaluationError())return kErrored;
  switch(module->status()){
    case js::ModuleStatus::New:case js::ModuleStatus::Unlinked:return kUninstantiated;
    case js::ModuleStatus::Linking:return kInstantiating;
    case js::ModuleStatus::Linked:return kInstantiated;
    case js::ModuleStatus::Evaluating:return kEvaluating;
    case js::ModuleStatus::EvaluatingAsync:case js::ModuleStatus::Evaluated:return kEvaluated;
    default:Crash("Invalid engine module status");
  }
}
Local<Value> Module::GetException()const{
  auto& frame=*Frame::current;JS::Rooted<js::ModuleObject*> module(frame.cx,ModuleObjectFor(*this));CHECK(module->hadEvaluationError());
  JS::RootedValue error(frame.cx,module->evaluationError());if(!JS_WrapValue(frame.cx,&error))return {};return frame.OwnValue(error);
}
Local<Value> Module::GetResourceName()const{return NativeScriptValue(ModuleOrigin(ModuleObjectFor(*this)),ScriptResource);}
int Module::GetIdentityHash()const{JS::AutoCheckCannotGC noGc;return ScriptInfoFor(ModuleOrigin(ModuleObjectFor(*this))).identity;}
bool Module::IsSourceTextModule()const{return ModuleObjectFor(*this)->hasCyclicModuleFields();}
bool Module::IsSyntheticModule()const{return ModuleObjectFor(*this)->hasSyntheticModuleFields();}
bool Module::HasTopLevelAwait()const{auto* module=ModuleObjectFor(*this);return module->hasCyclicModuleFields()&&module->hasTopLevelAwait();}
int Module::ScriptId()const{auto* module=ModuleObjectFor(*this);CHECK(IsSourceTextModule());return int(module->scriptSourceObject()->source()->id());}
Local<UnboundModuleScript> Module::GetUnboundModuleScript(){
  CHECK(IsSourceTextModule()&&GetStatus()<kEvaluating);auto& frame=*Frame::current;
  JS::RootedValue value(frame.cx,JS::ObjectValue(*ModuleOrigin(ModuleObjectFor(*this))));return frame.Own<UnboundModuleScript>(value);
}
Local<FixedArray> Module::GetModuleRequests()const{
  auto& frame=*Frame::current;JS::Rooted<js::ModuleObject*> module(frame.cx,ModuleObjectFor(*this));
  size_t count=module->hasCyclicModuleFields()?module->requestedModules().size():0;CHECK_LE(count,size_t(INT_MAX));
  JS::RootedObject output(frame.cx,NewNativeDataArray(frame,int(count)));if(!output)return {};
  JS::RootedObject origin(frame.cx,ModuleOrigin(module));JSAutoRealm home(frame.cx,origin);
  for(size_t index=0;index<count;++index){
    JS::RootedObject request(frame.cx,module->requestedModules()[index].moduleRequest());
    const auto line=module->requestedModules()[index].lineNumber();
    const auto column=module->requestedModules()[index].columnNumber().oneOriginValue();
    JS::RootedObject record(frame.cx,JS_NewObjectWithGivenProto(frame.cx,&nativeRequestClass,nullptr));if(!record)return {};
    JS::SetReservedSlot(record,0,JS::ObjectValue(*request));JS::SetReservedSlot(record,1,JS::ObjectValue(*origin));
    JS::SetReservedSlot(record,2,JS::DoubleValue(line));JS::SetReservedSlot(record,3,JS::DoubleValue(column));
    const auto& metadata=*ScriptInfoFor(origin).stencil->getInitial()->moduleMetadata;
    CHECK_LT(index,metadata.requestedModules.length());
    JS::SetReservedSlot(record,4,JS::DoubleValue(metadata.requestedModules[index].moduleRequest.value()));
    JS::RootedValue value(frame.cx,JS::ObjectValue(*record));
    if(!WriteNativeDataArray(frame,output,int(index),frame.Own<ModuleRequest>(value)))return {};
  }
  JS::RootedValue value(frame.cx,JS::ObjectValue(*output));return frame.Own<FixedArray>(value);
}
Local<String> ModuleRequest::GetSpecifier()const{
  auto& frame=*Frame::current;JS::RootedObject record(frame.cx,RequestRecord(*this));
  JS::RootedObject request(frame.cx,&JS::GetReservedSlot(record,0).toObject());
  JSAutoRealm home(frame.cx,request);
  JS::RootedString string(frame.cx,JS::GetModuleRequestSpecifier(frame.cx,request));if(!string)return {};
  JS::RootedValue value(frame.cx,JS::StringValue(string));return frame.Own<String>(value);
}
int ModuleRequest::GetSourceOffset()const{
  auto& frame=*Frame::current;JS::RootedObject request(frame.cx,RequestRecord(*this));
  JS::RootedObject origin(frame.cx,&JS::GetReservedSlot(request,1).toObject());
  JSAutoRealm home(frame.cx,origin);
  // The request holds the engine's position; measure it from the physical
  // start, which differs from the caller's origin when that was out of range.
  const auto* source=StencilSource(origin);
  int wantedLine=int(JS::GetReservedSlot(request,2).toNumber())-int(source->startLine());
  int wantedColumn=int(JS::GetReservedSlot(request,3).toNumber())-1;
  if(!wantedLine)wantedColumn-=int(source->startColumn().oneOriginValue())-1;
  CHECK_GE(wantedLine,0);CHECK_GE(wantedColumn,0);
  JS::RootedString text(frame.cx,JS::GetReservedSlot(origin,ScriptText).toString());
  JS::AutoStableStringChars chars(frame.cx);CHECK(chars.initTwoByte(frame.cx,text));
  size_t start=0,length=JS_GetStringLength(text);int line=0;
  for(size_t index=0;index<length&&line<wantedLine;++index){
    auto c=chars.twoByteChars()[index];
    if(c=='\r'||c=='\n'||c==0x2028||c==0x2029){
      if(c=='\r'&&index+1<length&&chars.twoByteChars()[index+1]=='\n')++index;
      ++line;start=index+1;
    }
  }
  CHECK_EQ(line,wantedLine);CHECK_LE(start+size_t(wantedColumn),length);
  CHECK_LE(start+size_t(wantedColumn),size_t(INT_MAX));return int(start+size_t(wantedColumn));
}
Local<FixedArray> ModuleRequest::GetImportAttributes()const{
  auto& frame=*Frame::current;JS::RootedObject record(frame.cx,RequestRecord(*this));
  JS::RootedObject request(frame.cx,&JS::GetReservedSlot(record,0).toObject());
  JS::RootedObject origin(frame.cx,&JS::GetReservedSlot(record,1).toObject());
  const auto& metadata=*ScriptInfoFor(origin).stencil->getInitial()->moduleMetadata;
  const size_t requestIndex=size_t(JS::GetReservedSlot(record,4).toNumber());
  CHECK_LT(requestIndex,metadata.moduleRequests.length());
  const auto& nativeAttributes=metadata.moduleRequests[requestIndex].attributes;
  JSAutoRealm home(frame.cx,request);
  CHECK_EQ(request->as<js::ModuleRequestObject>().attributes().length(),nativeAttributes.length());
  CHECK_LE(nativeAttributes.length(),size_t(INT_MAX/3));
  JS::RootedObject array(frame.cx,NewNativeDataArray(frame,int(nativeAttributes.length()*3)));if(!array)return {};
  for(size_t index=0;index<nativeAttributes.length();++index){
    const auto& attribute=request->as<js::ModuleRequestObject>().attributes()[index];
    JS::RootedValue key(frame.cx,JS::StringValue(attribute.key()));
    JS::RootedValue value(frame.cx,JS::StringValue(attribute.value()));
    if(!WriteNativeDataArray(frame,array,int(index*3),frame.Own<String>(key))||
       !WriteNativeDataArray(frame,array,int(index*3+1),frame.Own<String>(value)))return {};
    const auto offset=nativeAttributes[index].sourceOffset;CHECK_LE(offset,uint32_t(INT_MAX));
    if(!WriteNativeDataArray(frame,array,int(index*3+2),Integer::New(&frame.state->isolate,int(offset))))return {};
  }
  JS::RootedValue value(frame.cx,JS::ObjectValue(*array));return frame.Own<FixedArray>(value);
}
ModuleImportPhase ModuleRequest::GetPhase()const{
  auto& request=JS::GetReservedSlot(RequestRecord(*this),0).toObject().as<js::ModuleRequestObject>();
  return request.phase()==js::ImportPhase::Source?ModuleImportPhase::kSource:ModuleImportPhase::kEvaluation;
}
Location Module::SourceOffsetToLocation(int offset)const{return NativeSourceLocation(ModuleOrigin(ModuleObjectFor(*this)),offset);}
namespace {
Maybe<bool> InstantiateNativeModule(const Module& self,Local<Context> context,NativeModuleLoadScope& loading){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);if(entry.Terminated())return {};
  Context::Scope home(context);InstallNativeModuleLoad(*frame.state);
  JS::RootedObject module(frame.cx,ModuleObjectFor(self));
  JS::RootedObject result(frame.cx,JS_NewObjectWithGivenProto(frame.cx,&nativeLoadResultClass,nullptr));if(!result)return {};
  JS::SetReservedSlot(result,0,JS::Int32Value(0));JS::RootedValue host(frame.cx,JS::ObjectValue(*result));
  if(!JS::LoadRequestedModules(frame.cx,module,host,NativeModuleLoaded,NativeModuleRejected))return {};
  const auto status=JS::GetReservedSlot(result,0).toInt32();CHECK(status==1||status==2);
  if(status==2){JS::RootedValue error(frame.cx,JS::GetReservedSlot(result,1));JS_SetPendingException(frame.cx,error);return {};}
  if(!JS::ModuleLink(frame.cx,module))return {};return Just(true);
}
}
Maybe<bool> Module::InstantiateModule(Local<Context> context,ResolveModuleByIndexCallback callback,ResolveSourceByIndexCallback source){
  CHECK(callback);NativeModuleLoadScope loading(Current(context->isolate).cx,callback,source);
  return InstantiateNativeModule(*this,context,loading);
}
Maybe<bool> Module::InstantiateModule(Local<Context> context,ResolveModuleCallback callback,ResolveSourceCallback source){
  CHECK(callback);NativeModuleLoadScope loading(Current(context->isolate).cx,callback,source);
  return InstantiateNativeModule(*this,context,loading);
}

MaybeLocal<Value> Module::Evaluate(Local<Context> context){
  auto& frame=Current(context->isolate);NativeEntry entry(frame,context);if(entry.Terminated())return {};Context::Scope home(context);
  JS::RootedObject module(frame.cx,ModuleObjectFor(*this));JS::RootedValue result(frame.cx);
  if(!JS::ModuleEvaluate(frame.cx,module,&result))return {};
  // SpiderMonkey's ModuleEvaluate turns an uncatchable stop (a vm timeout or
  // TerminateExecution) into a rejection of the top-level capability with
  // undefined and returns the promise. V8 returns an empty result while
  // execution is terminating, and Node relies on that: ModuleWrap::Evaluate
  // only builds its outer-context promise for a non-empty result, which it
  // cannot do while terminating. Report the stop as V8 does.
  if(entry.Terminated())return {};
  return frame.OwnValue(result);
}
Local<Value> Module::GetModuleNamespace(){
  CHECK(GetStatus()>=kInstantiated);auto& frame=*Frame::current;JS::RootedObject module(frame.cx,ModuleObjectFor(*this));
  JSAutoRealm home(frame.cx,module);JS::RootedObject object(frame.cx,JS::GetModuleNamespace(frame.cx,module));if(!object)return {};
  JS::RootedValue value(frame.cx,JS::ObjectValue(*object));if(!JS_WrapValue(frame.cx,&value))return {};return frame.OwnValue(value);
}
Local<Module> Module::CreateSyntheticModule(Isolate* isolate,Local<String> name,
    const MemorySpan<const Local<String>>& exports,SyntheticModuleEvaluationSteps callback){
  auto& frame=Current(isolate);CheckNativePrimitiveAccess(frame);CHECK(callback&&JS::CurrentGlobalOrNull(frame.cx));
  ScriptCompiler::Source source(String::Empty(isolate),ScriptOrigin(name));
  JS::RootedObject record(frame.cx,NewScriptRecord(frame,source,nullptr));if(!record)return {};
  ScriptInfoFor(record).evaluation=callback;JS::RootedValue privateValue(frame.cx,JS::ObjectValue(*record));
  JS::RootedValueVector names(frame.cx);if(!names.reserve(exports.size()))return {};
  for(auto name:exports){JS::RootedValue value(frame.cx,Input(name));if(!JS_WrapValue(frame.cx,&value)||!names.append(value))return {};}
  JS::RootedObject module(frame.cx,JS::CreateSyntheticModule(frame.cx,names,EvaluateNativeSynthetic,privateValue));if(!module)return {};
  InstallNativeModuleLoad(*frame.state);JS::RootedValue value(frame.cx,JS::ObjectValue(*module));return frame.Own<Module>(value);
}
Maybe<bool> Module::SetSyntheticModuleExport(Isolate* isolate,Local<String> name,Local<Value> value){
  auto& frame=Current(isolate);CheckNativePrimitiveAccess(frame);JS::RootedObject module(frame.cx,ModuleObjectFor(*this));CHECK(IsSyntheticModule());
  JSAutoRealm home(frame.cx,module);JS::RootedValue nameValue(frame.cx,Input(name)),item(frame.cx,Input(value));
  if(!JS_WrapValue(frame.cx,&nameValue)||!JS_WrapValue(frame.cx,&item))return {};
  JS::RootedString key(frame.cx,nameValue.toString());
  // The engine refuses an undeclared name with a plain Error. V8 throws a
  // ReferenceError, which Node's SyntheticModule.setExport passes to its
  // caller, so the bridge checks the declared names first.
  JS::Rooted<JSAtom*> atom(frame.cx,js::AtomizeString(frame.cx,key));if(!atom)return {};
  bool declared=false;
  for(const auto& exported:module->as<js::ModuleObject>().syntheticExportNames())declared|=exported.get()==atom.get();
  if(!declared){
    JS::UniqueChars bytes=JS_EncodeStringToUTF8(frame.cx,key);if(!bytes)return {};
    auto format=[](void*,unsigned)->const JSErrorFormatString*{
      static constexpr auto error=NodeDiagnosticFormat(
          "NodeSyntheticExportUndefined",node_diagnostics::kSyntheticExportUndefined);
      return &error;
    };
    JS_ReportErrorNumberUTF8(frame.cx,format,nullptr,0,bytes.get());return {};
  }
  if(!JS::SetSyntheticModuleExport(frame.cx,module,key,item))return {};return Just(true);
}
bool Module::IsGraphAsync()const{
  CHECK(GetStatus()>=kInstantiated);auto& frame=*Frame::current;
  JS::RootedObjectVector pending(frame.cx),seen(frame.cx);CHECK(pending.append(ModuleObjectFor(*this)));
  while(!pending.empty()){
    JS::Rooted<js::ModuleObject*> module(frame.cx,&pending.back()->as<js::ModuleObject>());pending.popBack();
    bool visited=false;for(auto* previous:seen)if(previous==module){visited=true;break;}if(visited)continue;
    CHECK(seen.append(module));if(!module->hasCyclicModuleFields())continue;if(module->hasTopLevelAwait())return true;
    for(const auto& request:module->requestedModules()){
      if(request.moduleRequest()->phase()!=js::ImportPhase::Evaluation)continue;
      auto found=module->loadedModules().lookup(request.moduleRequest());CHECK(found);
      CHECK(pending.append(found->value()));
    }
  }
  return false;
}
namespace {
Local<Message> NativeStalledAwaitMessage(Frame& frame,js::ModuleObject* module){
  JSAutoRealm home(frame.cx,module);
  JS::RootedObject origin(frame.cx,ModuleOrigin(module));
  JS::Rooted<js::AbstractGeneratorObject*> generator(frame.cx,js::GetGeneratorObjectForModule(module));
  CHECK(generator&&generator->isSuspended()&&generator->isAfterAwait());
  JS::RootedScript script(frame.cx,generator->callee().nonLazyScript());
  const auto resume=script->resumeOffsets()[generator->resumeIndex()];
  CHECK_GE(resume,uint32_t(js::JSOpLength_Await));
  auto* pc=script->offsetToPC(resume-js::JSOpLength_Await);CHECK(JSOp(*pc)==JSOp::Await);
  JS::LimitedColumnNumberOneOrigin column;
  const auto line=js::PCToLineNumber(script,pc,&column);
  JS::RootedObject record(frame.cx,JS_NewObjectWithGivenProto(frame.cx,&nativeMessageClass,nullptr));
  if(!record)return {};
  JS::RootedString text(frame.cx,JS_NewStringCopyZ(frame.cx,"Top-level await promise never resolved"));
  if(!text)return {};
  JS::RootedString sourceLine(frame.cx,NativeSourceLine(frame.cx,script->scriptSource(),line));
  if(!sourceLine)return {};
  auto& info=ScriptInfoFor(origin);
  auto resource=JS::GetReservedSlot(origin,ScriptResource);
  JS::SetReservedSlot(record,MessageText,JS::StringValue(text));
  JS::SetReservedSlot(record,MessageResource,resource);
  JS::SetReservedSlot(record,MessageOriginResource,resource);
  JS::SetReservedSlot(record,MessageSourceLine,JS::StringValue(sourceLine));
  JS::SetReservedSlot(record,MessageSourceMap,JS::GetReservedSlot(origin,ScriptMap));
  const auto* scriptSource=script->scriptSource();
  const auto position=kandelo::node::MapNativeSourcePosition(line,column.oneOriginValue(),
      scriptSource->startLine(),scriptSource->startColumn().oneOriginValue(),{info.line,info.column});
  using kandelo::node::NativeSourceApiCoordinate;
  JS::SetReservedSlot(record,MessageLine,JS::Int32Value(NativeSourceApiCoordinate(position.line)));
  JS::SetReservedSlot(record,MessageColumn,JS::Int32Value(NativeSourceApiCoordinate(position.column-1)));
  JS::SetReservedSlot(record,MessageEndColumn,JS::Int32Value(NativeSourceApiCoordinate(position.column)));
  JS::SetReservedSlot(record,MessageOriginLine,JS::Int32Value(info.line));
  JS::SetReservedSlot(record,MessageOriginColumn,JS::Int32Value(info.column));
  JS::SetReservedSlot(record,MessageOriginKnown,JS::BooleanValue(true));
  JS::SetReservedSlot(record,MessageLevel,JS::Int32Value(Isolate::kMessageError));
  JS::RootedValue value(frame.cx,JS::ObjectValue(*record));return frame.Own<Message>(value);
}
}
std::pair<LocalVector<Module>,LocalVector<Message>> Module::GetStalledTopLevelAwaitMessages(Isolate* isolate){
  auto& frame=Current(isolate);frame.state->AssertForeground();CHECK(IsSourceTextModule());
  PreserveNativeFailure preserve(frame.cx);
  try {
  LocalVector<Module> modules(isolate);LocalVector<Message> messages(isolate);
  JS::RootedObjectVector pending(frame.cx),seen(frame.cx),stalled(frame.cx);
  auto require=[&](bool ok){if(!ok)bridge::FatalOutOfMemory(isolate,"Stalled top-level await diagnostics",false);};
  require(pending.append(ModuleObjectFor(*this)));
  while(!pending.empty()){
    JS::Rooted<js::ModuleObject*> module(frame.cx,&pending.back()->as<js::ModuleObject>());pending.popBack();
    bool visited=false;for(auto* previous:seen)if(previous==module){visited=true;break;}if(visited)continue;
    require(seen.append(module));if(!module->hasCyclicModuleFields())continue;
    // Keep upstream's leaf-first rule: a live async evaluation with no pending
    // module dependencies is waiting on its own await. Traverse evaluation
    // imports only, in their original order, and do not recurse into a leaf.
    if(module->asyncEvaluationOrder().isInteger()&&module->pendingAsyncDependencies()==0){
      require(stalled.append(module));continue;
    }
    auto requests=module->requestedModules();
    for(size_t i=requests.size();i>0;--i){
      auto* request=requests[i-1].moduleRequest();if(request->phase()!=js::ImportPhase::Evaluation)continue;
      auto found=module->loadedModules().lookup(request);CHECK(found);
      if(found->value()->hasCyclicModuleFields())require(pending.append(found->value()));
    }
  }
  modules.reserve(stalled.length());messages.reserve(stalled.length());
  for(size_t i=0;i<stalled.length();++i){
    JS::Rooted<js::ModuleObject*> module(frame.cx,&stalled[i]->as<js::ModuleObject>());
    JS::RootedValue value(frame.cx,JS::ObjectValue(*module));modules.push_back(frame.Own<Module>(value));
    auto message=NativeStalledAwaitMessage(frame,module);require(!message.IsEmpty());messages.push_back(message);
  }
  return {std::move(modules),std::move(messages)};
  }catch(const std::bad_alloc&){
    bridge::FatalOutOfMemory(isolate,"Stalled top-level await diagnostics",false);
  }
}
Local<Value> UnboundModuleScript::GetSourceURL(){return SourceComment(ScriptRecord(*this),false);}
Local<Value> UnboundModuleScript::GetSourceMappingURL(){return SourceComment(ScriptRecord(*this),true);}
int UnboundModuleScript::ScriptId()const{return int(StencilSource(ScriptRecord(*this))->id());}
MaybeLocal<UnboundScript> ScriptCompiler::CompileUnboundScript(Isolate* isolate,Source* source,CompileOptions flags,NoCacheReason){
  auto& frame=Current(isolate);NativeNoScriptEntry entry(frame);if(entry.Terminated())return {};
  CHECK(!source->GetResourceOptions().IsModule());
  RefPtr<JS::Stencil> stencil;
  {
    // Parser errors belong to the caller's actual realm and its Error hooks.
    JS::RootedObject realm(frame.cx,NativePrimitiveRealm(frame));if(!realm)return {};
    JSAutoRealm home(frame.cx,realm);
    stencil=CompileNativeStencil(frame,*source,flags,false);if(!stencil)return {};
  }
  // The successful unbound stencil remains realm-neutral. Its engine record
  // stays in private storage rather than keeping the compiling realm alive.
  JS::RootedObject storage(frame.cx,NativeTemplateRealm(frame));if(!storage)return {};
  JSAutoRealm home(frame.cx,storage);
  JS::RootedObject record(frame.cx,NewScriptRecord(frame,*source,stencil,flags));if(!record)return {};
  JS::RootedValue value(frame.cx,JS::ObjectValue(*record));return frame.Own<UnboundScript>(value);
}
Local<Script> UnboundScript::BindToCurrentContext(){
  auto& frame=*Frame::current;NativeNoScriptEntry entry(frame);if(entry.Terminated())return {};
  CHECK(JS::CurrentGlobalOrNull(frame.cx));JS::RootedObject original(frame.cx,ScriptRecord(*this));
  auto& info=ScriptInfoFor(original);CHECK(info.stencil);
  JS::RootedScript script(frame.cx,JS::InstantiateGlobalStencil(frame.cx,JS::InstantiateOptions(),info.stencil));if(!script)return {};
  try {
    auto copy=std::make_unique<NativeScriptInfo>(info);
    JS::RootedObject record(frame.cx,JS_NewObjectWithGivenProto(frame.cx,&nativeScriptClass,nullptr));if(!record)return {};
    for(auto slot:{ScriptText,ScriptResource,ScriptMap,ScriptHost}){
      JS::RootedValue value(frame.cx,JS::GetReservedSlot(original,slot));if(!JS_WrapValue(frame.cx,&value))return {};
      JS::SetReservedSlot(record,slot,value);
    }
    JS::RootedValue unbound(frame.cx,JS::ObjectValue(*original));if(!JS_WrapValue(frame.cx,&unbound))return {};
    JS::SetReservedSlot(record,ScriptOriginal,unbound);
    JS::SetReservedSlot(record,ScriptBound,JS::PrivateGCThingValue(script));
    JS::SetReservedSlot(record,ScriptInfo,JS::PrivateValue(copy.release()));
    JS::SetScriptPrivate(script,JS::ObjectValue(*record));
    JS::RootedValue value(frame.cx,JS::ObjectValue(*record));return frame.Own<Script>(value);
  }catch(const std::bad_alloc&){JS_ReportOutOfMemory(frame.cx);return {};}
}
int UnboundScript::ScriptId()const{return int(StencilSource(ScriptRecord(*this))->id());}
Local<Value> UnboundScript::GetScriptName(){return NativeScriptValue(ScriptRecord(*this),ScriptResource);}
Local<Value> UnboundScript::GetSourceURL(){return SourceComment(ScriptRecord(*this),false);}
Local<Value> UnboundScript::GetSourceMappingURL(){return SourceComment(ScriptRecord(*this),true);}
int UnboundScript::GetLineNumber(int offset){if(offset<0)return -1;return NativeSourceLocation(ScriptRecord(*this),offset).GetLineNumber();}
int UnboundScript::GetColumnNumber(int offset){if(offset<0)return -1;return NativeSourceLocation(ScriptRecord(*this),offset).GetColumnNumber();}
MaybeLocal<Function> ScriptCompiler::CompileFunction(Local<Context> context,Source* source,
    size_t argumentCount,Local<String>* arguments,size_t extensionCount,Local<Object>* extensions,
    CompileOptions flags,NoCacheReason){
  auto& frame=Current(context->isolate);NativeNoScriptEntry entry(frame);if(entry.Terminated())return {};
  Context::Scope home(context);CHECK(source&&!source->GetResourceOptions().IsModule());
  CHECK(arguments||!argumentCount);CHECK(extensions||!extensionCount);
  NativeCompilationInput compilation(frame.cx);
  if(!compilation.init(frame,*source,flags,false))return {};
  JS::RootedValueVector parameters(frame.cx);
  kandelo::node::cache::Fingerprint parameterFingerprint;parameterFingerprint.Word(argumentCount);
  // The engine's generated signature: "function (", the parameters joined by
  // ", ", then its fixed medial and final text.
  uint64_t wrapperLength=std::string_view("function (").size()+
      js::FunctionConstructorMedialSigils.size()+js::FunctionConstructorFinalBrace.size();
  if(argumentCount)wrapperLength+=2*uint64_t(argumentCount-1);
  if(!parameters.reserve(argumentCount))return {};
  for(size_t index=0;index<argumentCount;++index){
    CHECK(!arguments[index].IsEmpty());JS::RootedValue value(frame.cx,Input(arguments[index]));
    if(!JS_WrapValue(frame.cx,&value))return {};
    JS::RootedString string(frame.cx,value.toString());JS::AutoStableStringChars chars(frame.cx);
    if(!chars.initTwoByte(frame.cx,string))return {};
    const auto length=JS_GetStringLength(string);const auto* units=chars.twoByteChars();
    // Match the original API's IdentifierName check, including its per-UTF16
    // unit classification and allowance for backslashes. The actual parser
    // still validates escapes, reserved words and the complete parameter list.
    if(!length||(units[0]!='\\'&&!js::unicode::IsIdentifierStart(units[0])))return {};
    for(size_t unit=1;unit<length;++unit)
      if(units[unit]!='\\'&&!js::unicode::IsIdentifierPart(units[unit]))return {};
    parameterFingerprint.Text(units,length);wrapperLength+=length;
    if(!parameters.append(value))return {};
  }
  JS::EnvironmentChain environments(frame.cx,JS::SupportUnscopables::No);
  // V8 adds each extension around the preceding one (last wins). SpiderMonkey
  // treats the first vector element as innermost, so reverse the transport.
  for(size_t remaining=extensionCount;remaining>0;){
    const auto index=--remaining;
    CHECK(!extensions[index].IsEmpty());JS::RootedValue value(frame.cx,Input(extensions[index]));
    if(!JS_WrapValue(frame.cx,&value))return {};
    JS::RootedObject object(frame.cx,&value.toObject());
    if(js::IsScriptedProxy(js::UncheckedUnwrapWithoutExpose(object)))return {};
    if(!environments.append(object))return {};
  }
  // The engine creates and parses its own function signature. Parameter values
  // retain their full UTF16 length, including syntax errors and embedded NULs.
  compilation.setPhysicalOrigin(source->NativeOrigin(),wrapperLength);
  auto cached=ReadNativeStencilCache(frame,*source,compilation,flags,
      kandelo::node::cache::Kind::Function,parameterFingerprint.value,extensionCount!=0);
  if(cached.failed)return {};
  JS::Stencil* raw=nullptr;
  JS::RootedFunction function(frame.cx,JS::CompileFunction(frame.cx,environments,
      compilation.options,nullptr,JS::HandleValueArray(parameters),compilation.input,&raw,cached.stencil));
  RefPtr<JS::Stencil> stencil=already_AddRefed<JS::Stencil>(raw);
  if(!function){RecordNativeCompilationFailure(frame,*source,compilation.options,true);return {};}
  // The bridge script record identifies this native body compilation. Frame
  // capture retains that identity in the shared bridge source registry; the
  // engine keeps compiler offsets but no adapter-only classification flag.
  JS::RootedScript script(frame.cx,JS_GetFunctionScript(frame.cx,function));if(!script)return {};
  JS::RootedObject record(frame.cx,NewScriptRecord(frame,*source,std::move(stencil),flags));if(!record)return {};
  auto& cache=ScriptInfoFor(record).cache;cache.kind=kandelo::node::cache::Kind::Function;
  cache.parameters=parameterFingerprint.value;cache.nonSyntactic=extensionCount!=0;
  JS::SetScriptPrivate(script,JS::ObjectValue(*record));InstallNativeModuleLoad(*frame.state);
  JS::RootedValue value(frame.cx,JS::ObjectValue(*JS_GetFunctionObject(function)));
  return frame.Own<Function>(value);
}
ScriptOrigin Function::GetScriptOrigin()const{
  auto& frame=*Frame::current;NativeNoScriptEntry entry(frame);
  ScriptOrigin empty{Local<Value>()};if(entry.Terminated())return empty;
  JS::RootedObject object(frame.cx,UnwrapObject(frame.cx,cell().value));if(!object)return empty;
  JSAutoRealm home(frame.cx,object);JS::RootedFunction function(frame.cx,JS_GetObjectFunction(object));
  if(!function||!function->hasBaseScript())return empty;
  JS::RootedScript script(frame.cx,JS_GetFunctionScript(frame.cx,function));if(!script)return empty;
  JS::RootedValue metadata(frame.cx,JS::GetScriptPrivate(script));
  if(!metadata.isObject()||JS::GetClass(&metadata.toObject())!=&nativeScriptClass)return empty;
  JS::RootedObject record(frame.cx,&metadata.toObject());auto& info=ScriptInfoFor(record);
  auto resource=SourceComment(record,false);if(resource.IsEmpty())return empty;
  if(resource->IsUndefined())resource=NativeScriptValue(record,ScriptResource);
  auto map=SourceComment(record,true);if(map.IsEmpty())return empty;
  if(map->IsUndefined())map=NativeScriptValue(record,ScriptMap);
  if(resource.IsEmpty()||map.IsEmpty())return empty;
  return ScriptOrigin(resource,info.line,info.column,info.options.IsSharedCrossOrigin(),
      int(StencilSource(record)->id()),map,info.options.IsOpaque(),info.options.IsWasm(),
      info.options.IsModule(),NativeHostDefinedOptions(frame,record));
}
MaybeLocal<Script> ScriptCompiler::Compile(Local<Context> context,Source* source,CompileOptions flags,NoCacheReason reason){
  auto& frame=Current(context->isolate);NativeNoScriptEntry entry(frame);if(entry.Terminated())return {};Context::Scope home(context);
  Local<UnboundScript> script;if(!CompileUnboundScript(context->isolate,source,flags,reason).ToLocal(&script))return {};
  return script->BindToCurrentContext();
}
MaybeLocal<Script> Script::Compile(Local<Context> context,Local<String> text,ScriptOrigin* origin){
  ScriptOrigin unnamed{Local<Value>()};ScriptCompiler::Source source(text,origin?*origin:unnamed);
  return ScriptCompiler::Compile(context,&source);
}
MaybeLocal<Value> Script::Run(Local<Context> context){return Run(context,{});}
MaybeLocal<Value> Script::Run(Local<Context> context,Local<Data> host){
  auto& frame=Current(context->isolate);JS::RootedObject record(frame.cx,ScriptRecord(*this));
  JS::RootedObject global(frame.cx,JS::GetNonCCWObjectGlobal(record));auto bound=frame.OwnContext(global);
  NativeEntry entry(frame,bound);if(entry.Terminated())return {};Context::Scope home(bound);
  if(!host.IsEmpty()){
    CHECK(host->IsFixedArray());JS::RootedValue value(frame.cx,Input(host));if(!JS_WrapValue(frame.cx,&value))return {};
    JS::SetReservedSlot(record,ScriptHost,value);ScriptInfoFor(record).hostFactory=host->RootFactoryForStorage();
  }
  auto value=JS::GetReservedSlot(record,ScriptBound);CHECK(value.isPrivateGCThing());
  JS::RootedScript script(frame.cx,static_cast<JSScript*>(value.toGCThing()));JS::RootedValue result(frame.cx);
  if(!JS_ExecuteScript(frame.cx,script,&result))return {};return frame.OwnValue(result);
}
Local<UnboundScript> Script::GetUnboundScript(){
  auto& frame=*Frame::current;JS::RootedValue value(frame.cx,JS::GetReservedSlot(ScriptRecord(*this),ScriptOriginal));
  CHECK(value.isObject());return frame.Own<UnboundScript>(value);
}
int Script::ScriptId()const{return int(StencilSource(ScriptRecord(*this))->id());}
Local<Value> Script::GetResourceName(){return NativeScriptValue(ScriptRecord(*this),ScriptResource);}

namespace {
// V8 throws when a buffer's bytes cannot be allocated, and ends the process
// only when its own heap is full. SpiderMonkey reports both as out of memory,
// which the bridge treats as fatal.
void ReportNodeBufferAllocationFailure(JSContext* cx) {
  const auto format = [](void*, unsigned) -> const JSErrorFormatString* {
    static constexpr auto error = NodeDiagnosticFormat(
        "NodeArrayBufferAllocationFailed",
        node_diagnostics::kArrayBufferAllocationFailed);
    return &error;
  };
  JS_ReportErrorNumberUTF8(cx, format, nullptr, 0);
}
}  // namespace

void bridge::InitializeNativeDiagnosticFormats(JSContext* cx) {
  JS::ContextOptionsRef(cx)
      .setDynamicScriptErrorFormat(NodeParserErrorFormat<false>)
      .setModuleResolutionErrorFormatter(FormatNodeModuleResolutionDiagnostic)
      .setCompileErrorFormatter(FormatNodeCompileError)
      .setBufferAllocationFailureReporter(ReportNodeBufferAllocationFailure);
}

}
#include "kandelo-node/engine-code-cache-codecs-inl.h"
#endif
