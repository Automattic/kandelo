#ifndef KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#define KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#include "js/CharacterEncoding.h"
#include "util/Unicode.h"
#include "vm/JSScript.h"
#include "vm/SavedFrame.h"
#include <algorithm>
#include <string>
#include <string_view>
#include <tuple>
namespace kandelo::node {
// Whether a saved frame is a built-in function, which has no script. V8 shows
// one in an Error's stack only.
inline bool IsBuiltinFrame(js::SavedFrame& frame) {
  return frame.getKandeloSourceKind() == js::SavedFrame::KandeloSourceKind::Builtin;
}
// Advance a position over source text, counting lines as JavaScript does.
template <typename Number>
inline void AdvanceSourceCoordinates(const char16_t* units, size_t length,
                                     Number* line, Number* column, Number firstColumn) {
  for (size_t index = 0; index < length; ++index) {
    const char16_t unit = units[index];
    if (unit == '\r' || unit == '\n' || unit == 0x2028 || unit == 0x2029) {
      if (unit == '\r' && index + 1 < length && units[index + 1] == '\n') ++index;
      ++*line;
      *column = firstColumn;
    } else {
      ++*column;
    }
  }
}

inline bool IsSourceLineTerminator(char16_t unit) {
  return unit == '\r' || unit == '\n' || unit == 0x2028 || unit == 0x2029;
}

// Where code ends on the line [start, end): at a `//` comment, or at the end.
// Strings, templates and block comments are skipped; a regular expression
// literal that contains a quote or `//` before the comment can mislead it.
inline size_t SourceLineCodeEnd(const char16_t* units, size_t start, size_t end) {
  for (size_t index = start; index < end;) {
    const char16_t unit = units[index];
    if (unit == '\'' || unit == '"' || unit == '`') {
      for (++index; index < end && units[index] != unit; ++index) {
        if (units[index] == '\\') ++index;
      }
      ++index;
    } else if (unit == '/' && index + 1 < end && units[index + 1] == '/') {
      return index;
    } else if (unit == '/' && index + 1 < end && units[index + 1] == '*') {
      index += 2;
      while (index + 1 < end && !(units[index] == '*' && units[index + 1] == '/')) ++index;
      index += 2;
    } else {
      ++index;
    }
  }
  return end;
}

// WHY C++: this reads SpiderMonkey's C++ ScriptSource text inside the
// bridge, which embeds the engine through its C++ API.
//
// The start of an explicit class constructor's member name. V8 reports a
// class constructor at this member, while SpiderMonkey's extent starts at the
// class because toString returns the whole class. Only whitespace and
// comments separate the name, `constructor` or a quoted 'constructor', from
// the parameter list at `parameters`. `units` is the source text before
// `parameters`; the member lies after `classStart`. Returns Nothing when the
// text does not end in such a name.
inline mozilla::Maybe<size_t> FindConstructorMemberStart(
    const char16_t* units, size_t classStart, size_t parameters) {
  size_t index = parameters;
  while (index > classStart) {
    const char16_t unit = units[index - 1];
    if (IsSourceLineTerminator(unit)) {
      // The line before may end in a `//` comment.
      size_t lineEnd = index - 1;
      if (unit == '\n' && lineEnd > classStart && units[lineEnd - 1] == '\r') --lineEnd;
      size_t lineStart = lineEnd;
      while (lineStart > classStart && !IsSourceLineTerminator(units[lineStart - 1])) --lineStart;
      index = SourceLineCodeEnd(units, lineStart, lineEnd);
    } else if (js::unicode::IsSpace(unit)) {
      --index;
    } else if (unit == '/' && index - classStart >= 4 && units[index - 2] == '*') {
      size_t open = index - 2;
      while (open > classStart + 1 && !(units[open - 2] == '/' && units[open - 1] == '*')) --open;
      if (open <= classStart + 1) return mozilla::Nothing();
      index = open - 2;
    } else {
      break;
    }
  }
  if (index == classStart) return mozilla::Nothing();
  const char16_t last = units[index - 1];
  if (last == '\'' || last == '"') {
    for (size_t open = index - 1; open > classStart; --open) {
      if (units[open - 1] != last) continue;
      size_t escapes = 0;
      while (open - 1 - escapes > classStart && units[open - 2 - escapes] == '\\') ++escapes;
      if (escapes % 2 == 0) return mozilla::Some(open - 1);
    }
    return mozilla::Nothing();
  }
  static constexpr char16_t kName[] = u"constructor";
  constexpr size_t kLength = sizeof(kName) / sizeof(kName[0]) - 1;
  if (index - classStart < kLength) return mozilla::Nothing();
  const size_t start = index - kLength;
  for (size_t offset = 0; offset < kLength; ++offset) {
    if (units[start + offset] != kName[offset]) return mozilla::Nothing();
  }
  return mozilla::Some(start);
}

// SpiderMonkey positions are unsigned and bounded, while V8 accepts any
// signed 32-bit line and column offset. The bridge compiles at an in-range
// physical origin and maps each engine position through the caller's origin.
// Lines before the physical start belong to no compiled source, so they stay
// as they are. A function body begins on the line after its generated
// header, and the column offset applies only to the first caller line.
inline v8::NativeSourcePosition MapNativeSourcePosition(
    uint32_t line, uint32_t column, uint32_t physicalLine, uint32_t physicalColumn,
    v8::NativeSourceOrigin origin) {
  if (line < physicalLine) return {line, column};
  int64_t relativeLine = int64_t(line) - physicalLine;
  int64_t relativeColumn = column;
  if (relativeLine == 0) {
    relativeColumn -= int64_t(physicalColumn) - 1;
  } else if (origin.functionBody) {
    --relativeLine;
  }
  if (relativeLine == 0) relativeColumn += origin.columnOffset;
  return {origin.lineOffset + relativeLine + 1, relativeColumn};
}

inline v8::NativeSourcePosition MapNativeSourcePosition(
    const v8::NativeSourceRecord* record, uint32_t line, uint32_t column) {
  if (!record) return {line, column};
  const auto* source = record->source.get();
  return MapNativeSourcePosition(line, column, source->startLine(),
                                 source->startColumn().oneOriginValue(), record->origin);
}

// V8 computes positions in 32-bit signed arithmetic, so an offset near either
// limit wraps. Keep the arithmetic wide and wrap only at the API boundary.
inline int32_t NativeSourceApiCoordinate(int64_t coordinate) {
  return static_cast<int32_t>(coordinate);
}

inline int SourceHexDigit(char16_t c) {
  if (c >= u'0' && c <= u'9') return c - u'0';
  if (c >= u'a' && c <= u'f') return c - u'a' + 10;
  if (c >= u'A' && c <= u'F') return c - u'A' + 10;
  return -1;
}

// Inverse of js::QuoteString with a '"' quote (vm/Printer.cpp StringEscape):
// printable ASCII passes through, js_EscapeMap characters use their letter,
// and every other code unit is \xHH or \uHHHH.
inline bool UnquoteSourceString(std::u16string_view quoted, std::u16string* out) {
  if (quoted.size() < 2 || quoted.front() != u'"' || quoted.back() != u'"') return false;
  const size_t end = quoted.size() - 1;
  for (size_t i = 1; i < end; ++i) {
    char16_t c = quoted[i];
    if (c == u'"') return false;
    if (c != u'\\') { out->push_back(c); continue; }
    if (++i >= end) return false;
    switch (quoted[i]) {
      case u'b': out->push_back(u'\b'); break;
      case u'f': out->push_back(u'\f'); break;
      case u'n': out->push_back(u'\n'); break;
      case u'r': out->push_back(u'\r'); break;
      case u't': out->push_back(u'\t'); break;
      case u'v': out->push_back(u'\v'); break;
      case u'"': case u'\'': case u'\\': out->push_back(quoted[i]); break;
      case u'x': case u'u': {
        const size_t digits = quoted[i] == u'x' ? 2 : 4;
        if (i + digits >= end) return false;
        char16_t unit = 0;
        for (size_t d = 1; d <= digits; ++d) {
          int value = SourceHexDigit(quoted[i + d]);
          if (value < 0) return false;
          unit = char16_t(unit * 16 + value);
        }
        out->push_back(unit);
        i += digits;
        break;
      }
      default: return false;
    }
  }
  return true;
}

// V8's name for a function whose name the engine guessed from the code around
// it. The engine names the place: "outer/object.method" for the target of an
// assignment, with a "<" where the function is only passed along. V8 names the
// target alone and leaves other functions unnamed. In the target it writes a
// computed key as "<computed>", leaves out `this` and `prototype`, and starts
// with the function around it where that looks like a constructor.
inline std::u16string NativeGuessedFunctionName(std::u16string_view guess) {
  std::u16string constructor, name;
  auto add = [&name](std::u16string_view part) {
    if (part == u"this" || part == u"prototype") return;
    if (!name.empty()) name.push_back(u'.');
    name.append(part);
  };
  size_t at = 0, partsInPlace = 0;
  bool passedAlong = false;
  while (at < guess.size()) {
    const char16_t c = guess[at];
    if (c == u'/') {
      // An arrow function around it does not count, as it has no `this`.
      if (!passedAlong) constructor = partsInPlace == 1 && name[0] >= u'A' && name[0] <= u'Z' ? name : u"";
      name.clear();
      partsInPlace = 0;
      passedAlong = false;
      ++at;
    } else if (c == u'<') {
      passedAlong = true;
      ++at;
    } else if (c == u'.') {
      ++at;
    } else if (c == u'[') {
      // A key in brackets, which can hold brackets and quoted text itself.
      size_t end = at, depth = 0;
      do {
        if (guess[end] == u'"') {
          while (++end < guess.size() && guess[end] != u'"') end += guess[end] == u'\\';
        } else if (guess[end] == u'[') {
          ++depth;
        } else if (guess[end] == u']') {
          --depth;
        }
      } while (++end < guess.size() && depth);
      std::u16string key;
      if (end - at >= 2 && UnquoteSourceString(guess.substr(at + 1, end - at - 2), &key)) add(key);
      else add(u"<computed>");
      ++partsInPlace;
      at = std::min(end, guess.size());
    } else {
      const size_t end = std::min(guess.find_first_of(u"/<.[", at), guess.size());
      add(guess.substr(at, end - at));
      ++partsInPlace;
      at = end;
    }
  }
  if (passedAlong) return {};
  return constructor.empty() || name.empty() ? name : constructor + u"." + name;
}

// V8's name for the function of a frame, given the engine's, or null. Code
// that eval compiled is named "eval" where nothing else names it.
inline bool ReadNativeFunctionName(JSContext* cx, const v8::NativeSourceRecord* record,
                                   JS::MutableHandleString name) {
  if (!record) return true;
  if (record->constructedFunction) {
    name.set(nullptr);
  } else if (record->guessedName && name) {
    JSLinearString* linear = JS_EnsureLinearString(cx, name);
    if (!linear) return false;
    std::u16string text(JS::GetLinearStringLength(linear), u'\0');
    JS::CopyLinearStringChars(text.data(), linear, text.size());
    text = NativeGuessedFunctionName(text);
    name.set(text.empty() ? nullptr : JS_NewUCStringCopyN(cx, text.data(), text.size()));
    if (!text.empty() && !name) return false;
  }
  if ((!name || !JS_GetStringLength(name)) && record->evalOrigin) {
    name.set(JS_NewStringCopyZ(cx, "eval"));
    if (!name) return false;
  }
  return true;
}

// The caller-visible start of the record's function. A source whose text
// the engine no longer holds leaves the position unknown.
inline bool ReadNativeEnclosingPosition(JSContext* cx, v8::NativeSourceRecord& record) {
  if (record.enclosingPosition) return true;
  auto* source = record.source.get();
  const auto offset = std::get<1>(record.key);
  // An explicit constructor's member lies before its parameter list.
  const auto end = record.constructorParameters.valueOr(offset);
  uint32_t line = source->startLine();
  uint32_t column = source->startColumn().oneOriginValue();
  if (end != 0) {
    mozilla::Maybe<js::ScriptSource::DataReader> reader;
    bool loaded;
    if (!source->tryLoadSource(cx, reader, &loaded)) return false;
    if (!loaded || end > (*reader)->length()) return true;
    // Count UTF-16 coordinates over text read as strings; source offsets
    // may count UTF-8 units.
    auto advance = [&](uint32_t from, uint32_t to, bool member) {
      JS::RootedString text(cx, (*reader)->substring(cx, from, to));
      if (!text) return false;
      JS::AutoStableStringChars chars(cx);
      if (!chars.initTwoByte(cx, text)) return false;
      size_t length = JS_GetStringLength(text);
      if (member) {
        // A member the text does not show leaves the class start, as for a
        // synthesized constructor.
        length = FindConstructorMemberStart(chars.twoByteChars(), 0, length).valueOr(0);
      }
      AdvanceSourceCoordinates(chars.twoByteChars(), length, &line, &column, uint32_t{1});
      return true;
    };
    if (offset != 0 && !advance(0, offset, false)) return false;
    if (record.constructorParameters && !advance(offset, end, true)) return false;
  }
  record.enclosingPosition.emplace(MapNativeSourcePosition(&record, line, column));
  return true;
}
}
#endif
