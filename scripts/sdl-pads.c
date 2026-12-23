/* Reads every controller through SDL 3, whose DualSense driver reads hidraw the way Steam Input
 * does, for scripts/dualsense.sh. Prints one line per controller every 250 ms:
 *   PAD serial name type gyro=x,y,z accel=x,y,z south=0|1 up=0|1 lx=N battery=N% touch=0|1
 * and, after one second, sets the light bar of each DualSense whose serial starts with PREFIX to
 * 255,0,64 and starts its motors for three seconds, as a game would.
 * cc scripts/sdl-pads.c -o sdl-pads $(pkg-config --cflags --libs sdl3) && ./sdl-pads SECONDS [PREFIX] */
#include <SDL3/SDL.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    int seconds = argc > 1 ? atoi(argv[1]) : 10;
    const char *prefix = argc > 2 ? argv[2] : "";
    if (!SDL_Init(SDL_INIT_GAMEPAD)) { fprintf(stderr, "SDL_Init: %s\n", SDL_GetError()); return 1; }
    SDL_Gamepad *pads[16] = {0};
    int lit[16] = {0};
    Uint64 start = SDL_GetTicks(), last = 0;
    while (SDL_GetTicks() - start < (Uint64)seconds * 1000) {
        SDL_Event e;
        while (SDL_PollEvent(&e)) {
            if (e.type == SDL_EVENT_GAMEPAD_ADDED) {
                for (int i = 0; i < 16; i++) if (!pads[i]) {
                    pads[i] = SDL_OpenGamepad(e.gdevice.which);
                    SDL_SetGamepadSensorEnabled(pads[i], SDL_SENSOR_GYRO, true);
                    SDL_SetGamepadSensorEnabled(pads[i], SDL_SENSOR_ACCEL, true);
                    break;
                }
            }
        }
        Uint64 now = SDL_GetTicks();
        if (now - last >= 250) {
            last = now;
            for (int i = 0; i < 16; i++) {
                SDL_Gamepad *p = pads[i];
                if (!p || !SDL_GamepadConnected(p)) continue;
                float g[3] = {0}, a[3] = {0};
                SDL_GetGamepadSensorData(p, SDL_SENSOR_GYRO, g, 3);
                SDL_GetGamepadSensorData(p, SDL_SENSOR_ACCEL, a, 3);
                int percent = -1;
                SDL_GetGamepadPowerInfo(p, &percent);
                bool down = false;
                float x, y, pressure;
                SDL_GetGamepadTouchpadFinger(p, 0, 0, &down, &x, &y, &pressure);
                // Written 02-53-… when SDL asked the controller, 02:53:… when it asked the kernel
                char text[64] = "";
                const char *known = SDL_GetGamepadSerial(p), *serial = known ? text : NULL;
                if (known) SDL_strlcpy(text, known, sizeof text);
                for (char *c = text; *c; c++) if (*c == ':') *c = '-';
                printf("PAD %s \"%s\" %d gyro=%.3f,%.3f,%.3f accel=%.3f,%.3f,%.3f south=%d up=%d lx=%d battery=%d%% touch=%d\n",
                       serial ? serial : "-", SDL_GetGamepadName(p), (int)SDL_GetGamepadType(p), g[0], g[1], g[2], a[0], a[1], a[2],
                       SDL_GetGamepadButton(p, SDL_GAMEPAD_BUTTON_SOUTH), SDL_GetGamepadButton(p, SDL_GAMEPAD_BUTTON_DPAD_UP),
                       SDL_GetGamepadAxis(p, SDL_GAMEPAD_AXIS_LEFTX), percent, down);
                if (!lit[i] && now - start > 1000 && SDL_GetGamepadType(p) == SDL_GAMEPAD_TYPE_PS5
                    && serial && strncmp(serial, prefix, strlen(prefix)) == 0) {
                    lit[i] = 1;
                    SDL_SetGamepadLED(p, 255, 0, 64);
                    SDL_RumbleGamepad(p, 0xC000, 0x4000, 3000);
                }
            }
            fflush(stdout);
        }
        SDL_Delay(5);
    }
    for (int i = 0; i < 16; i++) if (pads[i]) SDL_CloseGamepad(pads[i]);
    SDL_Quit();
    return 0;
}
