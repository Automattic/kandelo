#include "shape.h"
#include <iostream>

/* The runtime is the program's, and is ready before this constructor. */
static struct Announcement {
    Announcement() { std::cout << "library ready" << std::endl; }
} announcement;

ShapeError::~ShapeError() = default;
Shape::~Shape() = default;

static thread_local int unwound = 0;
struct Guard {
    ~Guard() { ++unwound; }
};

void library_throw(int kind)
{
    Guard guard;
    if (kind == 0) throw ShapeError("from library");
    if (kind == 1) throw std::out_of_range("std");
    if (kind == 2) throw Box<int>{};
    throw 42;
}

int library_catch(void (*callback)())
{
    Guard guard;
    try {
        callback();
    } catch (const ShapeError &error) {
        return error.code;
    } catch (const std::exception &) {
        return 2;
    } catch (const Box<int> &) {
        return 3;
    } catch (...) {
        return 4;
    }
    return 0;
}

int library_area(const Shape &shape) { return shape.area(); }
const std::type_info &library_error_type() { return typeid(ShapeError); }
const std::type_info &library_box_type() { return typeid(Box<int>); }
Box<int> *library_make_box(int value)
{
    auto *box = new Box<int>;
    box->value = value;
    return box;
}
std::string library_join(const std::vector<std::string> &parts)
{
    std::string joined;
    for (const auto &part : parts) joined += part + "/";
    return joined;
}
int library_count() { return ++inline_counter(); }
int library_unwound() { return unwound; }
