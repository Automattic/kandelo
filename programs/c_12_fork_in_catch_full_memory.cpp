// C-12: a program whose memory is almost full forks in a destructor that runs
// because of an exception, many levels deep. Each frame holds its exception,
// which the fork saves. Whatever the fork runs out of, it returns ENOMEM or
// makes a child, and the program goes on.
#include <cerrno>
#include <cstdio>
#include <initializer_list>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

constexpr size_t PAGE = 64 * 1024;
constexpr int MOST = 512;
static void *pages[MOST];
static volatile int sum;

struct Numbered { int number; };

/** Fork with only `left` pages of memory left, and give the rest back. */
[[gnu::noinline]] static pid_t fork_with(int left) {
    int mapped = 0;
    while (mapped < MOST) {
        void *page = mmap(nullptr, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (page == MAP_FAILED) break;
        pages[mapped++] = page;
    }
    for (; left > 0 && mapped > 0; left--) munmap(pages[--mapped], PAGE);
    pid_t child = fork();
    int error = errno;
    while (mapped > 0) munmap(pages[--mapped], PAGE);
    errno = error;
    return child;
}

static pid_t fork_at(int depth, int left);

/** Goes on with the next level while an exception passes through its frame. */
struct Next {
    int depth, left;
    pid_t &child;
    ~Next() { child = fork_at(depth - 1, left); }
};

[[gnu::noinline]] static pid_t fork_at(int depth, int left) {
    if (depth == 0) return fork_with(left);
    pid_t child = 0;
    try {
        Next next{depth, left, child};
        throw Numbered{depth};
    } catch (const Numbered &caught) {
        sum = sum + caught.number;
    }
    return child;
}

int main() {
    int refused = 0, forked = 0;
    for (int left = 0; left < 16; left++) {
        for (int depth : {1, 60, 400}) {
            sum = 0;
            errno = 0;
            pid_t child = fork_at(depth, left);
            if (sum != depth * (depth + 1) / 2) { printf("FAIL: sum=%d\n", sum); return 1; }
            if (child == 0) _exit(7);
            if (child < 0) {
                if (errno != ENOMEM) { printf("FAIL: errno=%d\n", errno); return 1; }
                refused++;
                continue;
            }
            int status = 0;
            if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 7) {
                printf("FAIL: status=%x\n", status);
                return 1;
            }
            forked++;
        }
    }
    printf("%s %s PASS: C-12\n", refused ? "REFUSED" : "never refused", forked ? "FORKED" : "never forked");
    fflush(stdout);
    fprintf(stderr, "%d refused, %d forked\n", refused, forked);
    return 0;
}
