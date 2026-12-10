#pragma once

typedef struct SharedData {
    unsigned int bg_color;
    unsigned int scale_mode;
    unsigned int width;
    unsigned int height;
    float mouse_x;
    float mouse_y;
    float scroll_x;
    float scroll_y;
    unsigned char mouse_state[8];
    // Shine patch: how many times each button has gone down or up, so a
    // press and release handled inside one update still leave a trace
    // (`mouse_state` shows only where they ended).
    unsigned int mouse_changes[8];
} SharedData;

///////////////////////////////////////////////////////////////////////////////////////////////////////////////////////

typedef struct DrawParameters {
    void* buffer;
    unsigned int bg_color;
    int buffer_width;
    int buffer_height;
    int buffer_stride;
    int scale_mode;
} DrawParameters;
