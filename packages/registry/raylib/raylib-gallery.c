// raylib-gallery: lists the raylib examples installed in this computer and
// runs the one the user picks.
//
//   raylib-gallery          a full-screen list; Enter or a click runs the
//                           selected example, which returns here on exit
//   raylib-gallery NAME     runs one example and exits with its status
//   raylib-gallery --list   prints the installed example names
//   raylib-gallery --help   prints its usage
//
// The list is the directory listing of EXAMPLES_DIR, so it shows what the
// image actually installed. An example runs as its own process
// (posix_spawn), in RESOURCES_DIR/<category>, because upstream's examples
// open their data by the relative path resources/... from the directory
// that holds it. The gallery closes its own window before starting one:
// on a KMS display there is one DRM master, and the example needs it.
#include "raylib.h"

#include <dirent.h>
#include <errno.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define EXAMPLES_DIR "/usr/libexec/raylib/examples"
#define RESOURCES_DIR "/usr/share/raylib/examples"
#define MAX_EXAMPLES 128
#define NAME_MAX_LEN 64

extern char **environ;

static char examples[MAX_EXAMPLES][NAME_MAX_LEN];
static int exampleCount = 0;

static int CompareNames(const void *a, const void *b)
{
    return strcmp((const char *)a, (const char *)b);
}

// Reads the installed examples. A name is the upstream example name, such
// as core_3d_picking; its category is the part before the first '_'.
static int LoadExampleList(void)
{
    DIR *dir = opendir(EXAMPLES_DIR);
    if (dir == NULL) {
        fprintf(stderr, "raylib-gallery: %s: %s\n", EXAMPLES_DIR, strerror(errno));
        return -1;
    }
    struct dirent *entry;
    while ((entry = readdir(dir)) != NULL && exampleCount < MAX_EXAMPLES) {
        if (entry->d_name[0] == '.' || strchr(entry->d_name, '_') == NULL) continue;
        if (strlen(entry->d_name) >= NAME_MAX_LEN) continue;
        strcpy(examples[exampleCount++], entry->d_name);
    }
    closedir(dir);
    qsort(examples, exampleCount, NAME_MAX_LEN, CompareNames);
    return 0;
}

static int IsInstalled(const char *name)
{
    for (int i = 0; i < exampleCount; i++) {
        if (strcmp(examples[i], name) == 0) return 1;
    }
    return 0;
}

// Runs one example and waits for it. Returns its wait status, or -1 with
// a message in `error` when it could not be started.
static int RunExample(const char *name, char *error, size_t errorSize)
{
    char path[256], directory[256];
    size_t category = strcspn(name, "_");
    snprintf(path, sizeof(path), "%s/%s", EXAMPLES_DIR, name);
    snprintf(directory, sizeof(directory), "%s/%.*s", RESOURCES_DIR, (int)category, name);

    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    // An example without data (core_*, shapes_*) has no directory; it
    // runs in the gallery's own working directory.
    if (access(directory, F_OK) == 0) {
        posix_spawn_file_actions_addchdir_np(&actions, directory);
    }
    char *argv[] = { (char *)name, NULL };
    pid_t pid;
    int rc = posix_spawn(&pid, path, &actions, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    if (rc != 0) {
        snprintf(error, errorSize, "%s: %s", path, strerror(rc));
        return -1;
    }
    int status;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) {
            snprintf(error, errorSize, "waitpid: %s", strerror(errno));
            return -1;
        }
    }
    return status;
}

static void DescribeStatus(const char *name, int status, char *out, size_t outSize)
{
    if (WIFEXITED(status)) {
        snprintf(out, outSize, "%s exited with status %d", name, WEXITSTATUS(status));
    } else if (WIFSIGNALED(status)) {
        snprintf(out, outSize, "%s was killed by signal %d", name, WTERMSIG(status));
    } else {
        snprintf(out, outSize, "%s stopped (wait status %#x)", name, status);
    }
}

static void OpenGalleryWindow(void)
{
    SetConfigFlags(FLAG_WINDOW_RESIZABLE | FLAG_VSYNC_HINT);
    InitWindow(1024, 640, "raylib examples");
    // Escape is how an example returns here, so it does not also quit the
    // gallery: one press too many would otherwise end the session.
    SetExitKey(KEY_NULL);
    SetTargetFPS(60);
}

static int Gallery(void)
{
    int selected = 0, top = 0;
    char status[256] = "";
    OpenGalleryWindow();

    while (!WindowShouldClose() && !IsKeyPressed(KEY_Q)) {
        const int width = GetScreenWidth(), height = GetScreenHeight();
        const int titleSize = 40, rowSize = 28, rowHeight = 36, listTop = 110;
        const int visible = (height - listTop - 60) / rowHeight > 1 ? (height - listTop - 60) / rowHeight : 1;
        int launch = -1;

        if (exampleCount > 0) {
            if (IsKeyPressed(KEY_DOWN) || IsKeyPressedRepeat(KEY_DOWN)) selected++;
            if (IsKeyPressed(KEY_UP) || IsKeyPressedRepeat(KEY_UP)) selected--;
            if (IsKeyPressed(KEY_PAGE_DOWN)) selected += visible;
            if (IsKeyPressed(KEY_PAGE_UP)) selected -= visible;
            if (IsKeyPressed(KEY_HOME)) selected = 0;
            if (IsKeyPressed(KEY_END)) selected = exampleCount - 1;
            top -= (int)GetMouseWheelMove() * 3;

            Vector2 mouse = GetMousePosition();
            Vector2 delta = GetMouseDelta();
            int row = top + ((int)mouse.y - listTop) / rowHeight;
            int overList = mouse.y >= listTop && row >= top && row < top + visible && row < exampleCount;
            if (overList && (delta.x != 0 || delta.y != 0)) selected = row;
            if (overList && IsMouseButtonPressed(MOUSE_BUTTON_LEFT)) {
                selected = row;
                launch = row;
            }
            if (IsKeyPressed(KEY_ENTER) || IsKeyPressed(KEY_KP_ENTER)) launch = selected;

            if (selected < 0) selected = 0;
            if (selected >= exampleCount) selected = exampleCount - 1;
            if (selected < top) top = selected;
            if (selected >= top + visible) top = selected - visible + 1;
            if (top > exampleCount - visible) top = exampleCount - visible;
            if (top < 0) top = 0;
        }

        BeginDrawing();
        ClearBackground((Color){ 24, 24, 28, 255 });
        DrawText("raylib examples", 40, 30, titleSize, RAYWHITE);
        DrawText(TextFormat("raylib %s on OpenGL ES 3.0", RAYLIB_VERSION), 44, 76, 20, GRAY);
        if (exampleCount == 0) {
            DrawText("No examples are installed in " EXAMPLES_DIR, 40, listTop, rowSize, ORANGE);
        }
        for (int i = top; i < exampleCount && i < top + visible; i++) {
            int y = listTop + (i - top) * rowHeight;
            if (i == selected) DrawRectangle(30, y - 4, width - 60, rowHeight, (Color){ 230, 41, 55, 255 });
            DrawText(examples[i], 44, y, rowSize, i == selected ? WHITE : LIGHTGRAY);
        }
        DrawText(status[0] ? status : "Enter or click: run    Esc in an example: back here    Q: quit",
                 40, height - 44, 20, status[0] ? ORANGE : GRAY);
        EndDrawing();

        if (launch >= 0) {
            char error[256] = "";
            CloseWindow();
            int result = RunExample(examples[launch], error, sizeof(error));
            if (result < 0) snprintf(status, sizeof(status), "could not start %s", error);
            else DescribeStatus(examples[launch], result, status, sizeof(status));
            fprintf(stderr, "raylib-gallery: %s\n", status);
            OpenGalleryWindow();
            if (!IsWindowReady()) return 1;
        }
    }
    CloseWindow();
    return 0;
}

static const char usage[] =
    "usage: raylib-gallery [--list | EXAMPLE]\n"
    "\n"
    "Lists the raylib examples installed in " EXAMPLES_DIR " and runs the\n"
    "one you choose, in " RESOURCES_DIR "/<category>.\n"
    "\n"
    "  (no argument)  a full-screen list: arrow keys, Page Up/Down, Home/End,\n"
    "                 the mouse wheel or the pointer choose an example; Enter\n"
    "                 or a click runs it; Esc in the example returns; Q quits\n"
    "  EXAMPLE        run one example and exit with its status\n"
    "  --list         print the installed example names\n"
    "  --help         print this help\n"
    "  --version      print the raylib version\n";

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "--help") == 0) {
        fputs(usage, stdout);
        return 0;
    }
    if (argc == 2 && strcmp(argv[1], "--version") == 0) {
        printf("raylib-gallery (raylib %s)\n", RAYLIB_VERSION);
        return 0;
    }
    if (LoadExampleList() != 0) return 1;
    if (argc == 2 && strcmp(argv[1], "--list") == 0) {
        for (int i = 0; i < exampleCount; i++) puts(examples[i]);
        return 0;
    }
    if (argc == 2 && argv[1][0] != '-') {
        if (!IsInstalled(argv[1])) {
            fprintf(stderr, "raylib-gallery: no example named %s (see raylib-gallery --list)\n", argv[1]);
            return 2;
        }
        char error[256] = "";
        int status = RunExample(argv[1], error, sizeof(error));
        if (status < 0) {
            fprintf(stderr, "raylib-gallery: could not start %s\n", error);
            return 127;
        }
        if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
        return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
    }
    if (argc != 1) {
        fputs(usage, stderr);
        return 2;
    }
    return Gallery();
}
