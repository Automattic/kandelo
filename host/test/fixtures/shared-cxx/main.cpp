/* Uses a C++ library across every language feature that needs one runtime. */
#include "shape.h"
#include <cstdio>
#include <sys/wait.h>
#include <thread>
#include <unistd.h>

static int failures;
#define CHECK(condition) do { \
    if (!(condition)) { ++failures; printf("FAILED line %d: %s\n", __LINE__, #condition); } \
} while (0)

struct Square : Shape {
    int side;
    explicit Square(int side) : side(side) {}
    int area() const override { return side * side; }
};

static int caught(int kind)
{
    try {
        library_throw(kind);
    } catch (const ShapeError &error) {
        return error.what() == std::string("from library") ? error.code : -1;
    } catch (const std::exception &error) {
        return error.what() == std::string("std") ? 2 : -2;
    } catch (const Box<int> &) {
        return 3;
    } catch (int number) {
        return number;
    }
    return -3;
}

static void check_exceptions()
{
    int before = library_unwound();
    /* Library to program, by a type of each kind, with cleanup on the way. */
    CHECK(caught(0) == 7 && caught(1) == 2 && caught(2) == 3 && caught(3) == 42);
    CHECK(library_unwound() == before + 4);
    /* Program to library. */
    CHECK(library_catch([] { throw ShapeError("x"); }) == 7);
    CHECK(library_catch([] { throw std::logic_error("y"); }) == 2);
    CHECK(library_catch([] { throw Box<int>{}; }) == 3);
    CHECK(library_catch([] { throw 1.5; }) == 4);
    /* Through a library frame that catches nothing it throws again. */
    CHECK(library_catch([] {}) == 0);
}

int main()
{
    check_exceptions();
    Square square(5);
    const Shape &shape = square;
    CHECK(library_area(square) == 25 && dynamic_cast<const Square *>(&shape));
    CHECK(typeid(ShapeError) == library_error_type() && typeid(Box<int>) == library_box_type());
    Box<int> *box = library_make_box(9);
    CHECK(box->value == 9 && typeid(*box) == typeid(Box<int>));
    delete box;
    CHECK(library_join({"a", "b"}) == "a/b/");
    /* A static variable of an inline function is one object. */
    CHECK(library_count() == 1 && ++inline_counter() == 2 && library_count() == 3);

    std::thread(check_exceptions).join();
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        check_exceptions();
        fflush(stdout);
        _exit(failures != 0);
    }
    int status = 1;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    puts(failures ? "failed" : "passed");
    return failures != 0;
}
