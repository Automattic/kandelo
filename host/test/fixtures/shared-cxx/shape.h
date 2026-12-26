/* The interface of the C++ library of the shared-library fixture. */
#ifndef SHAPE_H
#define SHAPE_H
#include <stdexcept>
#include <string>
#include <typeinfo>
#include <vector>

struct ShapeError : std::runtime_error {
    using std::runtime_error::runtime_error;
    ~ShapeError() override;
    int code = 7;
};

struct Shape {
    virtual ~Shape();
    virtual int area() const = 0;
};

/* Defined in every module that uses them. */
template <typename T> struct Box {
    virtual ~Box() = default;
    T value{};
};
inline int &inline_counter() { static int counter = 0; return counter; }

void library_throw(int kind);
int library_catch(void (*callback)());
int library_area(const Shape &);
const std::type_info &library_error_type();
const std::type_info &library_box_type();
Box<int> *library_make_box(int value);
std::string library_join(const std::vector<std::string> &);
int library_count();
int library_unwound();
#endif
