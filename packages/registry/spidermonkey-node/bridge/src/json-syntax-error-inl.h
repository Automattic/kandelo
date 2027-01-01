// WHY: C++ because it words the errors that the C++ bridge creates on
// SpiderMonkey's side of Node's V8 API; the text it reads is an engine string.
//
// V8's message for a JSON text that does not parse. SpiderMonkey stops at the
// same texts but describes them in its own words ("JSON.parse: expected ','
// or ']' after array element at line 1 column 3 of the JSON data"), and Node
// programs, its REPL and its tests observe V8's. This file rescans the text
// and reproduces the choices of v8/src/json/json-parser.cc: which rule fails
// first, where, and which words describe it.
//
// It includes no engine header, so it can be compiled alone and compared with
// a real Node (tools/check-json-syntax-errors.mjs).
#pragma once

#include <cstddef>
#include <initializer_list>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace kandelo::node {

template <typename Char>
class JsonSyntaxErrorScanner {
 public:
  JsonSyntaxErrorScanner(const Char* text, size_t length) : text_(text), length_(length) {}

  // Sets |message| and returns true when the text is not valid JSON.
  bool Describe(std::u16string* message) {
    if (Scan()) return false;
    *message = std::move(message_);
    return true;
  }

 private:
  static constexpr int kEnd = -1;
  // V8 quotes the whole text up to 20 characters, and otherwise ten on each
  // side of the error.
  static constexpr size_t kContext = 10;

  int At(size_t index) const { return index < length_ ? int(text_[index]) : kEnd; }
  int Current() const { return At(at_); }
  int Next() { ++at_; return Current(); }
  static bool IsDigit(int c) { return c >= '0' && c <= '9'; }
  static bool IsHexDigit(int c) {
    return IsDigit(c) || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
  }
  void SkipDigits() { while (IsDigit(Current())) ++at_; }
  void SkipWhitespace() {
    for (int c = Current(); c == ' ' || c == '\t' || c == '\n' || c == '\r';) c = Next();
  }
  // Takes |c| when it is the next token.
  bool Take(char c) {
    SkipWhitespace();
    if (Current() != c) return false;
    ++at_;
    return true;
  }

  void Append(std::string_view ascii) { for (char c : ascii) message_.push_back(char16_t(c)); }
  void Quote(size_t begin, size_t end) {
    message_.push_back(u'"');
    for (size_t i = begin; i < end; ++i) message_.push_back(char16_t(text_[i]));
    message_.push_back(u'"');
  }

  // "<what> in JSON at position 3 (line 1 column 4)", at the current
  // character. "\r\n" is one line break.
  bool FailAt(std::string_view what) {
    size_t line = 1, start = 0;
    for (size_t i = 0; i < at_; ++i) {
      if (text_[i] == '\r' && i + 1 < at_ && text_[i + 1] == '\n') ++i;
      if (text_[i] == '\r' || text_[i] == '\n') { ++line; start = i + 1; }
    }
    Append(what);
    Append(" at position " + std::to_string(at_) + " (line " + std::to_string(line) +
           " column " + std::to_string(at_ - start + 1) + ")");
    return false;
  }

  // The current character begins no token that is allowed here.
  bool FailUnexpected() {
    const int c = Current();
    if (c == kEnd) { Append("Unexpected end of JSON input"); return false; }
    if (IsDigit(c) || c == '-') return FailAt("Unexpected number in JSON");
    if (c == '"') return FailAt("Unexpected string in JSON");
    // The texts of common mistakes are quoted alone: naming their first
    // character would only confuse.
    for (std::string_view special : {"[object Object]", "undefined", "Infinity", "NaN"}) {
      if (length_ != special.size()) continue;
      size_t i = 0;
      while (i < length_ && int(text_[i]) == special[i]) ++i;
      if (i < length_) continue;
      Quote(0, length_);
      Append(" is not valid JSON");
      return false;
    }
    Append("Unexpected token '");
    message_.push_back(char16_t(c));
    Append("', ");
    const bool shorten = length_ > 2 * kContext;
    const bool cutBefore = shorten && at_ >= kContext;
    const bool cutAfter = shorten && at_ < length_ - kContext;
    if (cutBefore) Append("...");
    Quote(cutBefore ? at_ - kContext : 0, cutAfter ? at_ + kContext : length_);
    if (cutAfter) Append("...");
    Append(" is not valid JSON");
    return false;
  }

  bool ScanLiteral(std::string_view word) {
    for (char expected : word) {
      if (Current() != expected) return FailUnexpected();
      ++at_;
    }
    return true;
  }

  bool ScanNumber() {
    if (Current() == '-') ++at_;
    if (Current() == '0') {
      if (IsDigit(Next())) return FailAt("Unexpected number in JSON");
    } else {
      if (!IsDigit(Current())) return FailAt("No number after minus sign in JSON");
      SkipDigits();
    }
    if (Current() == '.') {
      if (!IsDigit(Next())) return FailAt("Unterminated fractional number in JSON");
      SkipDigits();
    }
    if (Current() == 'e' || Current() == 'E') {
      Next();
      if (Current() == '-' || Current() == '+') ++at_;
      if (!IsDigit(Current())) return FailAt("Exponent part is missing a number in JSON");
      SkipDigits();
    }
    return true;
  }

  // The characters after the opening quote, and the closing quote.
  bool ScanString() {
    for (;; ++at_) {
      const int c = Current();
      if (c == kEnd) return FailAt("Unterminated string in JSON");
      if (c == '"') { ++at_; return true; }
      if (c < 0x20) return FailAt("Bad control character in string literal in JSON");
      if (c != '\\') continue;
      const int escape = Next();
      // V8 looks escapes up in a table of Latin-1 characters.
      if (escape == kEnd || escape > 0xFF) return FailUnexpected();
      if (escape == 'u') {
        for (int i = 0; i < 4; ++i) {
          if (!IsHexDigit(Next())) return FailAt("Bad Unicode escape in JSON");
        }
      } else if (escape == 0 || std::string_view("\"\\/bfnrt").find(char(escape)) == std::string_view::npos ||
                 escape > 0x7F) {
        return FailAt("Bad escaped character in JSON");
      }
    }
  }

  bool ScanPropertyName(std::string_view expected) {
    if (!Take('"')) return FailAt(expected);
    if (!ScanString()) return false;
    return Take(':') || FailAt("Expected ':' after property name in JSON");
  }

  bool Scan() {
    // The open arrays (false) and objects (true). A list instead of
    // recursion: the text decides how deep it nests.
    std::vector<bool> open;
    for (;;) {
      // A value starts here.
      SkipWhitespace();
      const int c = Current();
      if (c == '{') {
        ++at_;
        if (!Take('}')) {
          if (!ScanPropertyName("Expected property name or '}' in JSON")) return false;
          open.push_back(true);
          continue;
        }
      } else if (c == '[') {
        ++at_;
        if (!Take(']')) {
          open.push_back(false);
          continue;
        }
      } else if (c == '"') {
        ++at_;
        if (!ScanString()) return false;
      } else if (IsDigit(c) || c == '-') {
        if (!ScanNumber()) return false;
      } else if (c == 't') {
        if (!ScanLiteral("true")) return false;
      } else if (c == 'f') {
        if (!ScanLiteral("false")) return false;
      } else if (c == 'n') {
        if (!ScanLiteral("null")) return false;
      } else {
        return FailUnexpected();
      }
      // A value ended here. Close what it completes.
      for (;;) {
        if (open.empty()) {
          SkipWhitespace();
          return Current() == kEnd || FailAt("Unexpected non-whitespace character after JSON");
        }
        const bool object = open.back();
        if (Take(',')) {
          if (object && !ScanPropertyName("Expected double-quoted property name in JSON")) return false;
          break;
        }
        if (!Take(object ? '}' : ']')) {
          return FailAt(object ? "Expected ',' or '}' after property value in JSON"
                               : "Expected ',' or ']' after array element in JSON");
        }
        open.pop_back();
      }
    }
  }

  const Char* text_;
  size_t length_;
  size_t at_ = 0;
  std::u16string message_;
};

}  // namespace kandelo::node
