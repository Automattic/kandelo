/*
 * sdl2_gamecontroller_smoke: a gamepad reaches an unmodified SDL2 program.
 *
 * Driven by host/test/sdl2-gamecontroller.test.ts (Node) and
 * apps/browser-demos/test/gamepad-evdev.spec.ts (browser). The host
 * connects a standard gamepad after SDL starts; SDL must discover it by
 * rescanning /dev/input, open it as a game controller with a mapping it
 * derives from the evdev codes, report button and axis motion by their
 * game-controller names, and report its removal.
 *
 * Markers: READY:init once SDL is up, READY:events once the controller is
 * open, READY:disconnect once the expected input has arrived. Exits 0 after
 * SDL_CONTROLLERDEVICEREMOVED, 1 on a timeout or SDL error.
 */
#include <SDL2/SDL.h>
#include <stdio.h>

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    if (SDL_Init(SDL_INIT_GAMECONTROLLER) != 0) {
        printf("FAIL: SDL_Init(GAMECONTROLLER): %s\n", SDL_GetError());
        return 1;
    }
    printf("READY:init joysticks=%d\n", SDL_NumJoysticks());

    SDL_GameController *pad = NULL;
    int saw_a = 0, saw_left = 0, saw_trigger = 0, asked_disconnect = 0;
    Uint32 deadline = SDL_GetTicks() + 30000;
    while (!SDL_TICKS_PASSED(SDL_GetTicks(), deadline)) {
        SDL_Event ev;
        if (!SDL_WaitEventTimeout(&ev, 50)) continue;
        switch (ev.type) {
        case SDL_CONTROLLERDEVICEADDED: {
            pad = SDL_GameControllerOpen(ev.cdevice.which);
            if (!pad) {
                printf("FAIL: SDL_GameControllerOpen: %s\n", SDL_GetError());
                return 1;
            }
            SDL_Joystick *joy = SDL_GameControllerGetJoystick(pad);
            char *mapping = SDL_GameControllerMapping(pad);
            printf("ADDED name=%s vendor=%04x product=%04x buttons=%d axes=%d hats=%d\n",
                   SDL_GameControllerName(pad),
                   SDL_GameControllerGetVendor(pad),
                   SDL_GameControllerGetProduct(pad),
                   SDL_JoystickNumButtons(joy), SDL_JoystickNumAxes(joy),
                   SDL_JoystickNumHats(joy));
            printf("MAPPING %s\n", mapping ? mapping : "(none)");
            SDL_free(mapping);
            printf("READY:events\n");
            break;
        }
        case SDL_CONTROLLERBUTTONDOWN:
            printf("BUTTON %s down\n",
                   SDL_GameControllerGetStringForButton((SDL_GameControllerButton)ev.cbutton.button));
            if (ev.cbutton.button == SDL_CONTROLLER_BUTTON_A) saw_a = 1;
            break;
        case SDL_CONTROLLERAXISMOTION:
            if (ev.caxis.axis == SDL_CONTROLLER_AXIS_LEFTX && ev.caxis.value <= -32000 && !saw_left) {
                printf("AXIS leftx %d\n", ev.caxis.value);
                saw_left = 1;
            }
            if (ev.caxis.axis == SDL_CONTROLLER_AXIS_TRIGGERRIGHT && ev.caxis.value >= 32000 && !saw_trigger) {
                printf("AXIS righttrigger %d\n", ev.caxis.value);
                saw_trigger = 1;
            }
            break;
        case SDL_CONTROLLERDEVICEREMOVED:
            printf("REMOVED\n");
            if (pad) SDL_GameControllerClose(pad);
            SDL_Quit();
            return 0;
        default:
            break;
        }
        if (saw_a && saw_left && saw_trigger && !asked_disconnect) {
            printf("READY:disconnect\n");
            asked_disconnect = 1;
        }
    }
    printf("FAIL: timed out (pad=%p a=%d left=%d trigger=%d)\n", (void *)pad, saw_a, saw_left, saw_trigger);
    return 1;
}
