// C-13: a program whose memory is taken up to 2 GiB forks in a destructor that
// runs because of an exception. What the fork saves lies above 2 GiB.
//
// WebAssembly hands a 32-bit address to JavaScript as a signed number, so host
// code that forgets to convert it fails only there. The program takes address
// space without touching it, so the test uses little memory.
#include <cstdint>
#include <cstdio>
#include <initializer_list>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int sum;

struct Numbered { int number; };

static pid_t fork_at(int depth);

/** Goes on with the next level while an exception passes through its frame. */
struct Next {
    int depth;
    pid_t &child;
    ~Next() { child = fork_at(depth - 1); }
};

[[gnu::noinline]] static pid_t fork_at(int depth) {
    if (depth == 0) return fork();
    pid_t child = 0;
    try {
        Next next{depth, child};
        throw Numbered{depth};
    } catch (const Numbered &caught) {
        sum = sum + caught.number;
    }
    return child;
}

/** Map blocks of `size` bytes until one lies at or above 2 GiB. */
static bool take(size_t size) {
    void *block;
    do {
        block = mmap(nullptr, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (block == MAP_FAILED) return false;
    } while (reinterpret_cast<uintptr_t>(block) < 0x80000000u);
    return true;
}

int main() {
    // The large blocks leave gaps, which the small ones fill.
    if (!take(256 << 20) || !take(16 << 20) || !take(64 << 10)) { puts("FAIL: no memory above 2 GiB"); return 1; }
    for (int depth : {1, 60, 400}) {
        sum = 0;
        pid_t child = fork_at(depth);
        bool right = sum == depth * (depth + 1) / 2;
        if (child == 0) _exit(right ? 7 : 8);
        int status = 0;
        if (!right || child < 0 || waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 7) {
            printf("FAIL: depth=%d sum=%d child=%d status=%x\n", depth, sum, child, status);
            return 1;
        }
    }
    puts("PASS: C-13");
    return 0;
}
