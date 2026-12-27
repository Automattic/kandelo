// Uses parts of the C++ runtime that a program in C does not contain.
#include <iostream>
#include <map>
#include <sstream>
#include <stdexcept>
#include <string>
#include <typeinfo>
#ifdef THREADS
#include <mutex>
#include <thread>
#endif

struct Base { virtual ~Base() {} };
struct Derived : Base {};
struct Announcer {
    Announcer() { std::cout << "constructed" << std::endl; }
    ~Announcer() { std::cout << "destroyed" << std::endl; }
} announcer;

// Another library catches what this one throws: both use one runtime.
extern "C" void throw_error(void) { throw std::out_of_range("thrown by a library"); }

extern "C" int run(void)
{
    static const std::map<std::string, int> values = {{"six", 6}, {"seven", 7}};
    std::ostringstream text;
    text.precision(3);
    text << values.at("six") * values.at("seven") << ' ' << 1.25;
    try {
        values.at("eight");
        return 1;
    } catch (const std::exception &error) {
        text << ' ' << typeid(error).name();
    }
    Base *object = new Derived;
    if (!dynamic_cast<Derived *>(object)) return 2;
    delete object;
    int number = 0;
    std::istringstream("17") >> number;
    if (number != 17) return 3;
#ifdef THREADS
    std::once_flag once;
    int calls = 0, caught = 0;
    std::thread([&] {
        std::call_once(once, [&] { ++calls; });
        try { throw 5; } catch (int value) { caught = value; }
    }).join();
    std::call_once(once, [&] { ++calls; });
    text << " thread " << calls << ' ' << caught;
#endif
    std::cout << text.str() << std::endl;
    return 42;
}
