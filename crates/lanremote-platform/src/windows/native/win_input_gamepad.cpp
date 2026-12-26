#include "win_internal.h"

#include <initguid.h>
#include <setupapi.h>
#include <winioctl.h>
#include <math.h>

// ViGEmBus device interface GUID: {96E42B22-F5E9-42F8-B043-ED0F932F014F}
DEFINE_GUID(
    GUID_DEVINTERFACE_BUSENUM_VIGEM,
    0x96E42B22, 0xF5E9, 0x42F8,
    0xB0, 0x43, 0xED, 0x0F, 0x93, 0x2F, 0x01, 0x4F
);

// ============================================================================
// SendInput Keyboard & Mouse Injection
// ============================================================================

static SRWLOCK g_input_lock = SRWLOCK_INIT;
static uint8_t g_held_vk[256] = {};
static uint8_t g_synth_mod_vk[256] = {};
static uint8_t g_held_mouse_btn[5] = {};
static float g_rel_rem_x = 0.0f;
static float g_rel_rem_y = 0.0f;

static inline int16_t neg_stick_i16(int16_t v) {
    return (v == -32768) ? 32767 : (int16_t)(-v);
}

static bool is_extended_vk(WORD vk) {
    switch (vk) {
        case VK_INSERT:
        case VK_DELETE:
        case VK_HOME:
        case VK_END:
        case VK_PRIOR:
        case VK_NEXT:
        case VK_LEFT:
        case VK_UP:
        case VK_RIGHT:
        case VK_DOWN:
        case VK_RCONTROL:
        case VK_RMENU:
        case VK_LWIN:
        case VK_RWIN:
        case VK_APPS:
        case VK_NUMLOCK:
        case VK_DIVIDE:
        case VK_SNAPSHOT:
            return true;
        default:
            return false;
    }
}

static WORD logical_key_to_vk(const char *key, uint16_t vk_hint) {
    if (key && key[0]) {
        size_t len = strlen(key);
        if (len == 1) {
            char c = key[0];
            if (c >= 'A' && c <= 'Z') return (WORD)c;
            if (c >= 'a' && c <= 'z') return (WORD)(c - 'a' + 'A');
            if (c >= '0' && c <= '9') return (WORD)c;
        }
        if (len == 4 && strncmp(key, "Num", 3) == 0 && key[3] >= '0' && key[3] <= '9') {
            return (WORD)key[3];
        }
        if (strcmp(key, "Enter") == 0) return VK_RETURN;
        if (strcmp(key, "Return") == 0) return VK_RETURN;
        if (strcmp(key, "Escape") == 0) return VK_ESCAPE;
        if (strcmp(key, "Backspace") == 0) return VK_BACK;
        if (strcmp(key, "Tab") == 0) return VK_TAB;
        if (strcmp(key, "Space") == 0) return VK_SPACE;
        if (strcmp(key, "Delete") == 0) return VK_DELETE;
        if (strcmp(key, "Insert") == 0) return VK_INSERT;
        if (strcmp(key, "Home") == 0) return VK_HOME;
        if (strcmp(key, "End") == 0) return VK_END;
        if (strcmp(key, "PageUp") == 0) return VK_PRIOR;
        if (strcmp(key, "PageDown") == 0) return VK_NEXT;
        if (strcmp(key, "ArrowLeft") == 0) return VK_LEFT;
        if (strcmp(key, "ArrowUp") == 0) return VK_UP;
        if (strcmp(key, "ArrowRight") == 0) return VK_RIGHT;
        if (strcmp(key, "ArrowDown") == 0) return VK_DOWN;
        if (strcmp(key, "Semicolon") == 0) return VK_OEM_1;
        if (strcmp(key, "Equals") == 0) return VK_OEM_PLUS;
        if (strcmp(key, "Comma") == 0) return VK_OEM_COMMA;
        if (strcmp(key, "Minus") == 0) return VK_OEM_MINUS;
        if (strcmp(key, "Period") == 0) return VK_OEM_PERIOD;
        if (strcmp(key, "Slash") == 0) return VK_OEM_2;
        if (strcmp(key, "Backtick") == 0) return VK_OEM_3;
        if (strcmp(key, "OpenBracket") == 0) return VK_OEM_4;
        if (strcmp(key, "Backslash") == 0) return VK_OEM_5;
        if (strcmp(key, "CloseBracket") == 0) return VK_OEM_6;
        if (strcmp(key, "Quote") == 0) return VK_OEM_7;
        if (strcmp(key, "Shift") == 0) return VK_SHIFT;
        if (strcmp(key, "Control") == 0) return VK_CONTROL;
        if (strcmp(key, "Alt") == 0) return VK_MENU;
        if (strcmp(key, "Meta") == 0 || strcmp(key, "Super") == 0) return VK_LWIN;
        if (strcmp(key, "CapsLock") == 0) return VK_CAPITAL;
        if (key[0] == 'F' && len >= 2 && len <= 3) {
            int fnum = atoi(key + 1);
            if (fnum >= 1 && fnum <= 24) {
                return (WORD)(VK_F1 + (fnum - 1));
            }
        }
    }
    if (vk_hint > 0 && vk_hint < 256) return (WORD)vk_hint;
    return 0;
}

static void send_key_vk(WORD vk, bool pressed) {
    if (vk == 0 || vk >= 256) return;
    INPUT inp = {};
    inp.type = INPUT_KEYBOARD;
    inp.ki.wVk = vk;
    inp.ki.wScan = (WORD)MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
    inp.ki.dwFlags = (pressed ? 0 : KEYEVENTF_KEYUP) | (is_extended_vk(vk) ? KEYEVENTF_EXTENDEDKEY : 0);
    inp.ki.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
    SendInput(1, &inp, sizeof(INPUT));
}

static bool compute_abs_virtual_coord(uint32_t display_id, float norm_x, float norm_y, LONG *out_x, LONG *out_y) {
    if (!isfinite(norm_x) || !isfinite(norm_y)) return false;
    if (norm_x < 0.0f) norm_x = 0.0f;
    if (norm_x > 1.0f) norm_x = 1.0f;
    if (norm_y < 0.0f) norm_y = 0.0f;
    if (norm_y > 1.0f) norm_y = 1.0f;

    RECT rc = {};
    if (!lr_win_get_display_device_name(display_id, nullptr, &rc, nullptr)) {
        rc.left = 0;
        rc.top = 0;
        rc.right = GetSystemMetrics(SM_CXSCREEN);
        rc.bottom = GetSystemMetrics(SM_CYSCREEN);
    }

    int32_t vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    int32_t vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    int32_t vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    int32_t vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw <= 1) vw = GetSystemMetrics(SM_CXSCREEN);
    if (vh <= 1) vh = GetSystemMetrics(SM_CYSCREEN);
    if (vw <= 1 || vh <= 1) return false;

    double mon_w = (double)(rc.right - rc.left);
    double mon_h = (double)(rc.bottom - rc.top);
    double px = (double)rc.left + (double)norm_x * (mon_w > 1.0 ? mon_w - 1.0 : 0.0);
    double py = (double)rc.top + (double)norm_y * (mon_h > 1.0 ? mon_h - 1.0 : 0.0);

    double nx = (px - (double)vx) * 65535.0 / (double)(vw - 1);
    double ny = (py - (double)vy) * 65535.0 / (double)(vh - 1);
    if (nx < 0.0) nx = 0.0;
    if (nx > 65535.0) nx = 65535.0;
    if (ny < 0.0) ny = 0.0;
    if (ny > 65535.0) ny = 65535.0;

    *out_x = (LONG)(nx + 0.5);
    *out_y = (LONG)(ny + 0.5);
    return true;
}

static bool fill_mouse_button_flags(int32_t button, bool pressed, DWORD *flags, DWORD *data) {
    *data = 0;
    switch (button) {
        case 0: *flags = pressed ? MOUSEEVENTF_LEFTDOWN : MOUSEEVENTF_LEFTUP; return true;
        case 1: *flags = pressed ? MOUSEEVENTF_RIGHTDOWN : MOUSEEVENTF_RIGHTUP; return true;
        case 2: *flags = pressed ? MOUSEEVENTF_MIDDLEDOWN : MOUSEEVENTF_MIDDLEUP; return true;
        case 3: *flags = pressed ? MOUSEEVENTF_XDOWN : MOUSEEVENTF_XUP; *data = XBUTTON1; return true;
        case 4: *flags = pressed ? MOUSEEVENTF_XDOWN : MOUSEEVENTF_XUP; *data = XBUTTON2; return true;
        default: return false;
    }
}

bool lr_win_input_mouse_move(uint32_t display_id, float norm_x, float norm_y) {
    lr_win_init_dpi_awareness();
    LONG ax = 0, ay = 0;
    if (!compute_abs_virtual_coord(display_id, norm_x, norm_y, &ax, &ay)) return false;

    INPUT inp = {};
    inp.type = INPUT_MOUSE;
    inp.mi.dx = ax;
    inp.mi.dy = ay;
    inp.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    inp.mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
    return SendInput(1, &inp, sizeof(INPUT)) == 1;
}

bool lr_win_input_mouse_button(uint32_t display_id, float norm_x, float norm_y, int32_t button, bool pressed) {
    lr_win_init_dpi_awareness();
    LONG ax = 0, ay = 0;
    if (!compute_abs_virtual_coord(display_id, norm_x, norm_y, &ax, &ay)) return false;

    DWORD bflags = 0, bdata = 0;
    if (!fill_mouse_button_flags(button, pressed, &bflags, &bdata)) return false;

    // Combine move and button transition into one atomic INPUT so concurrent
    // MouseMoveCoalescer events cannot interleave between positioning and clicking.
    INPUT inp = {};
    inp.type = INPUT_MOUSE;
    inp.mi.dx = ax;
    inp.mi.dy = ay;
    inp.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | bflags;
    inp.mi.mouseData = bdata;
    inp.mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;

    UINT sent = SendInput(1, &inp, sizeof(INPUT));
    if (button >= 0 && button < 5 && (sent == 1 || !pressed)) {
        AcquireSRWLockExclusive(&g_input_lock);
        g_held_mouse_btn[button] = pressed ? 1 : 0;
        ReleaseSRWLockExclusive(&g_input_lock);
    }
    return sent == 1;
}

bool lr_win_input_mouse_move_relative(float dx, float dy) {
    if (!isfinite(dx) || !isfinite(dy)) return false;
    AcquireSRWLockExclusive(&g_input_lock);
    float total_x = g_rel_rem_x + dx;
    float total_y = g_rel_rem_y + dy;
    if (!isfinite(total_x)) total_x = 0.0f;
    if (!isfinite(total_y)) total_y = 0.0f;
    if (total_x > 32768.0f) total_x = 32768.0f;
    if (total_x < -32768.0f) total_x = -32768.0f;
    if (total_y > 32768.0f) total_y = 32768.0f;
    if (total_y < -32768.0f) total_y = -32768.0f;
    LONG ix = (LONG)total_x;
    LONG iy = (LONG)total_y;
    g_rel_rem_x = total_x - (float)ix;
    g_rel_rem_y = total_y - (float)iy;
    ReleaseSRWLockExclusive(&g_input_lock);

    if (ix == 0 && iy == 0) return true;

    INPUT inp = {};
    inp.type = INPUT_MOUSE;
    inp.mi.dx = ix;
    inp.mi.dy = iy;
    inp.mi.dwFlags = MOUSEEVENTF_MOVE;
    inp.mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
    return SendInput(1, &inp, sizeof(INPUT)) == 1;
}

bool lr_win_input_mouse_button_relative(int32_t button, bool pressed) {
    DWORD bflags = 0, bdata = 0;
    if (!fill_mouse_button_flags(button, pressed, &bflags, &bdata)) return false;

    INPUT inp = {};
    inp.type = INPUT_MOUSE;
    inp.mi.dwFlags = bflags;
    inp.mi.mouseData = bdata;
    inp.mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;

    UINT sent = SendInput(1, &inp, sizeof(INPUT));
    if (button >= 0 && button < 5 && (sent == 1 || !pressed)) {
        AcquireSRWLockExclusive(&g_input_lock);
        g_held_mouse_btn[button] = pressed ? 1 : 0;
        ReleaseSRWLockExclusive(&g_input_lock);
    }
    return sent == 1;
}

bool lr_win_input_mouse_wheel(float dx, float dy) {
    if (!isfinite(dx) || !isfinite(dy)) return false;
    if (dx > 32768.0f) dx = 32768.0f;
    if (dx < -32768.0f) dx = -32768.0f;
    if (dy > 32768.0f) dy = 32768.0f;
    if (dy < -32768.0f) dy = -32768.0f;
    INPUT inps[2] = {};
    UINT count = 0;

    if (fabsf(dy) > 0.01f) {
        // Protocol matches macOS CGScrollEventUnitPixel: positive dy scrolls up.
        int32_t delta = (int32_t)(dy * (float)WHEEL_DELTA / 24.0f);
        if (delta == 0) delta = dy > 0.0f ? WHEEL_DELTA / 4 : -WHEEL_DELTA / 4;
        inps[count].type = INPUT_MOUSE;
        inps[count].mi.dwFlags = MOUSEEVENTF_WHEEL;
        inps[count].mi.mouseData = (DWORD)delta;
        inps[count].mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
        count++;
    }
    if (fabsf(dx) > 0.01f) {
        int32_t hdelta = (int32_t)(-dx * (float)WHEEL_DELTA / 24.0f);
        if (hdelta == 0) hdelta = dx > 0.0f ? -WHEEL_DELTA / 4 : WHEEL_DELTA / 4;
        inps[count].type = INPUT_MOUSE;
        inps[count].mi.dwFlags = MOUSEEVENTF_HWHEEL;
        inps[count].mi.mouseData = (DWORD)hdelta;
        inps[count].mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
        count++;
    }
    if (count == 0) return true;
    return SendInput(count, inps, sizeof(INPUT)) > 0;
}

bool lr_win_input_key(
    const char *logical_key,
    uint16_t vk_hint,
    bool pressed,
    bool shift,
    bool ctrl,
    bool alt,
    bool meta
) {
    WORD vk = logical_key_to_vk(logical_key, vk_hint);
    if (vk == 0) return false;

    AcquireSRWLockExclusive(&g_input_lock);
    bool is_mod_key = (vk == VK_SHIFT || vk == VK_LSHIFT || vk == VK_RSHIFT ||
                       vk == VK_CONTROL || vk == VK_LCONTROL || vk == VK_RCONTROL ||
                       vk == VK_MENU || vk == VK_LMENU || vk == VK_RMENU ||
                       vk == VK_LWIN || vk == VK_RWIN);
    if (pressed && !is_mod_key) {
        if (shift && !g_held_vk[VK_SHIFT] && !g_held_vk[VK_LSHIFT] && !g_held_vk[VK_RSHIFT]) { send_key_vk(VK_SHIFT, true); g_held_vk[VK_SHIFT] = 1; g_synth_mod_vk[VK_SHIFT] = 1; }
        if (ctrl && !g_held_vk[VK_CONTROL] && !g_held_vk[VK_LCONTROL] && !g_held_vk[VK_RCONTROL]) { send_key_vk(VK_CONTROL, true); g_held_vk[VK_CONTROL] = 1; g_synth_mod_vk[VK_CONTROL] = 1; }
        if (alt && !g_held_vk[VK_MENU] && !g_held_vk[VK_LMENU] && !g_held_vk[VK_RMENU]) { send_key_vk(VK_MENU, true); g_held_vk[VK_MENU] = 1; g_synth_mod_vk[VK_MENU] = 1; }
        if (meta && !g_held_vk[VK_LWIN] && !g_held_vk[VK_RWIN]) { send_key_vk(VK_LWIN, true); g_held_vk[VK_LWIN] = 1; g_synth_mod_vk[VK_LWIN] = 1; }
    }

    send_key_vk(vk, pressed);
    g_held_vk[vk] = pressed ? 1 : 0;
    if (is_mod_key) {
        g_synth_mod_vk[vk] = 0;
    }

    if (!pressed && !is_mod_key) {
        if (g_synth_mod_vk[VK_SHIFT]) { send_key_vk(VK_SHIFT, false); g_held_vk[VK_SHIFT] = 0; g_synth_mod_vk[VK_SHIFT] = 0; }
        if (g_synth_mod_vk[VK_CONTROL]) { send_key_vk(VK_CONTROL, false); g_held_vk[VK_CONTROL] = 0; g_synth_mod_vk[VK_CONTROL] = 0; }
        if (g_synth_mod_vk[VK_MENU]) { send_key_vk(VK_MENU, false); g_held_vk[VK_MENU] = 0; g_synth_mod_vk[VK_MENU] = 0; }
        if (g_synth_mod_vk[VK_LWIN]) { send_key_vk(VK_LWIN, false); g_held_vk[VK_LWIN] = 0; g_synth_mod_vk[VK_LWIN] = 0; }
    }
    ReleaseSRWLockExclusive(&g_input_lock);
    return true;
}

void lr_win_input_release_all(void) {
    AcquireSRWLockExclusive(&g_input_lock);
    for (int i = 0; i < 256; i++) {
        if (g_held_vk[i]) {
            send_key_vk((WORD)i, false);
            g_held_vk[i] = 0;
        }
        g_synth_mod_vk[i] = 0;
    }
    for (int b = 0; b < 5; b++) {
        if (g_held_mouse_btn[b]) {
            DWORD bflags = 0, bdata = 0;
            if (fill_mouse_button_flags(b, false, &bflags, &bdata)) {
                INPUT inp = {};
                inp.type = INPUT_MOUSE;
                inp.mi.dwFlags = bflags;
                inp.mi.mouseData = bdata;
                inp.mi.dwExtraInfo = (ULONG_PTR)LR_WIN_INPUT_EXTRA_MAGIC;
                SendInput(1, &inp, sizeof(INPUT));
            }
            g_held_mouse_btn[b] = 0;
        }
    }
    g_rel_rem_x = 0.0f;
    g_rel_rem_y = 0.0f;
    ReleaseSRWLockExclusive(&g_input_lock);
}

// ============================================================================
// XInput Gamepad Reader (dynamically loaded)
// ============================================================================

struct LR_XINPUT_GAMEPAD {
    WORD wButtons;
    BYTE bLeftTrigger;
    BYTE bRightTrigger;
    SHORT sThumbLX;
    SHORT sThumbLY;
    SHORT sThumbRX;
    SHORT sThumbRY;
};

struct LR_XINPUT_STATE {
    DWORD dwPacketNumber;
    LR_XINPUT_GAMEPAD Gamepad;
};

typedef DWORD(WINAPI *PFN_XInputGetState)(DWORD user_index, LR_XINPUT_STATE *state);

static PFN_XInputGetState load_xinput_get_state(void) {
    static volatile LONG loaded = 0;
    static PFN_XInputGetState fn = nullptr;
    if (InterlockedCompareExchange(&loaded, 1, 0) == 0) {
        const wchar_t *dlls[] = { L"xinput1_4.dll", L"xinput1_3.dll", L"xinput9_1_0.dll" };
        for (int i = 0; i < 3; i++) {
            HMODULE mod = LoadLibraryW(dlls[i]);
            if (mod) {
                fn = (PFN_XInputGetState)GetProcAddress(mod, "XInputGetState");
                if (fn) break;
            }
        }
        InterlockedExchange(&loaded, 2);
    } else {
        while (InterlockedCompareExchange(&loaded, 2, 2) != 2) {
            YieldProcessor();
        }
    }
    return fn;
}

bool lr_win_gamepad_poll(int32_t index, LRWinGamepadState *out) {
    if (!out || index < 0 || index >= 4) return false;
    PFN_XInputGetState fn = load_xinput_get_state();
    if (!fn) return false;

    LR_XINPUT_STATE st = {};
    if (fn((DWORD)index, &st) != ERROR_SUCCESS) return false;

    const WORD xb = st.Gamepad.wButtons;
    uint16_t btns = 0;
    if (xb & 0x1000) btns |= (1u << 0);  // A
    if (xb & 0x2000) btns |= (1u << 1);  // B
    if (xb & 0x4000) btns |= (1u << 2);  // X
    if (xb & 0x8000) btns |= (1u << 3);  // Y
    if (xb & 0x0100) btns |= (1u << 4);  // LB
    if (xb & 0x0200) btns |= (1u << 5);  // RB
    if (xb & 0x0020) btns |= (1u << 6);  // Back
    if (xb & 0x0010) btns |= (1u << 7);  // Start
    if (xb & 0x0400) btns |= (1u << 8);  // Guide
    if (xb & 0x0040) btns |= (1u << 9);  // L3
    if (xb & 0x0080) btns |= (1u << 10); // R3
    if (xb & 0x0001) btns |= (1u << 11); // D-pad Up
    if (xb & 0x0002) btns |= (1u << 12); // D-pad Down
    if (xb & 0x0004) btns |= (1u << 13); // D-pad Left
    if (xb & 0x0008) btns |= (1u << 14); // D-pad Right

    out->index = (uint8_t)index;
    out->buttons = btns;
    out->left_trigger = st.Gamepad.bLeftTrigger;
    out->right_trigger = st.Gamepad.bRightTrigger;
    out->left_stick_x = st.Gamepad.sThumbLX;
    // Invert Y axis to match protocol/evdev convention (negative = up).
    out->left_stick_y = neg_stick_i16(st.Gamepad.sThumbLY);
    out->right_stick_x = st.Gamepad.sThumbRX;
    out->right_stick_y = neg_stick_i16(st.Gamepad.sThumbRY);
    return true;
}

// ============================================================================
// ViGEmBus Virtual Xbox 360 Controller (direct kernel IOCTL interface)
// ============================================================================

#define LR_VIGEM_COMMON_VERSION 0x0001
#define LR_VIGEM_IOCTL_BASE 0x801
#define LR_IOCTL_VIGEM_PLUGIN_TARGET \
    CTL_CODE(FILE_DEVICE_BUS_EXTENDER, LR_VIGEM_IOCTL_BASE + 0x000, METHOD_BUFFERED, FILE_WRITE_DATA)
#define LR_IOCTL_VIGEM_UNPLUG_TARGET \
    CTL_CODE(FILE_DEVICE_BUS_EXTENDER, LR_VIGEM_IOCTL_BASE + 0x001, METHOD_BUFFERED, FILE_WRITE_DATA)
#define LR_IOCTL_VIGEM_CHECK_VERSION \
    CTL_CODE(FILE_DEVICE_BUS_EXTENDER, LR_VIGEM_IOCTL_BASE + 0x002, METHOD_BUFFERED, FILE_WRITE_DATA)
#define LR_IOCTL_VIGEM_WAIT_DEVICE_READY \
    CTL_CODE(FILE_DEVICE_BUS_EXTENDER, LR_VIGEM_IOCTL_BASE + 0x003, METHOD_BUFFERED, FILE_WRITE_DATA)
#define LR_IOCTL_XUSB_SUBMIT_REPORT \
    CTL_CODE(FILE_DEVICE_BUS_EXTENDER, LR_VIGEM_IOCTL_BASE + 0x201, METHOD_BUFFERED, FILE_WRITE_DATA)

struct LR_VIGEM_PLUGIN_TARGET {
    ULONG Size;
    ULONG SerialNo;
    ULONG TargetType; // 0 = Xbox360Wired
    USHORT VendorId;
    USHORT ProductId;
};

struct LR_VIGEM_UNPLUG_TARGET {
    ULONG Size;
    ULONG SerialNo;
};

struct LR_VIGEM_CHECK_VERSION {
    ULONG Size;
    ULONG Version;
};

struct LR_VIGEM_WAIT_DEVICE_READY {
    ULONG Size;
    ULONG SerialNo;
};

struct LR_XUSB_REPORT {
    USHORT wButtons;
    BYTE bLeftTrigger;
    BYTE bRightTrigger;
    SHORT sThumbLX;
    SHORT sThumbLY;
    SHORT sThumbRX;
    SHORT sThumbRY;
};

struct LR_XUSB_SUBMIT_REPORT {
    ULONG Size;
    ULONG SerialNo;
    LR_XUSB_REPORT Report;
};

static const int LR_VIGEM_MAX_SLOTS = 4;
static SRWLOCK g_vigem_lock = SRWLOCK_INIT;
static HANDLE g_vigem_handle = INVALID_HANDLE_VALUE;
static bool g_vigem_plugged[LR_VIGEM_MAX_SLOTS] = {};

static bool vigem_ioctl_overlapped(HANDLE h, DWORD code, void *in_buf, DWORD in_size, DWORD timeout_ms) {
    OVERLAPPED ov = {};
    ov.hEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!ov.hEvent) return false;

    DWORD returned = 0;
    BOOL ok = DeviceIoControl(h, code, in_buf, in_size, nullptr, 0, &returned, &ov);
    if (!ok) {
        if (GetLastError() == ERROR_IO_PENDING) {
            DWORD w = WaitForSingleObject(ov.hEvent, timeout_ms);
            if (w == WAIT_OBJECT_0) {
                ok = GetOverlappedResult(h, &ov, &returned, FALSE);
            } else {
                CancelIoEx(h, &ov);
                // Wait for cancellation completion before `ov` leaves stack scope.
                (void)GetOverlappedResult(h, &ov, &returned, TRUE);
                ok = FALSE;
            }
        }
    }
    CloseHandle(ov.hEvent);
    return ok != FALSE;
}

static bool find_vigem_device_path(wchar_t out_path[MAX_PATH]) {
    out_path[0] = L'\0';
    HDEVINFO devs = SetupDiGetClassDevsW(
        &GUID_DEVINTERFACE_BUSENUM_VIGEM,
        nullptr,
        nullptr,
        DIGCF_PRESENT | DIGCF_DEVICEINTERFACE
    );
    if (devs == INVALID_HANDLE_VALUE) return false;

    SP_DEVICE_INTERFACE_DATA if_data = {};
    if_data.cbSize = sizeof(if_data);
    bool found = false;

    for (DWORD idx = 0; SetupDiEnumDeviceInterfaces(devs, nullptr, &GUID_DEVINTERFACE_BUSENUM_VIGEM, idx, &if_data); idx++) {
        DWORD needed = 0;
        SetupDiGetDeviceInterfaceDetailW(devs, &if_data, nullptr, 0, &needed, nullptr);
        if (needed == 0 || needed > 4096) continue;

        BYTE *buf = (BYTE *)calloc(1, needed);
        if (!buf) continue;
        SP_DEVICE_INTERFACE_DETAIL_DATA_W *detail = (SP_DEVICE_INTERFACE_DETAIL_DATA_W *)buf;
        detail->cbSize = sizeof(SP_DEVICE_INTERFACE_DETAIL_DATA_W);

        if (SetupDiGetDeviceInterfaceDetailW(devs, &if_data, detail, needed, nullptr, nullptr)) {
            wcsncpy_s(out_path, MAX_PATH, detail->DevicePath, _TRUNCATE);
            found = true;
            free(buf);
            break;
        }
        free(buf);
    }

    SetupDiDestroyDeviceInfoList(devs);
    return found;
}

static HANDLE open_vigem_bus(void) {
    wchar_t path[MAX_PATH] = {};
    if (!find_vigem_device_path(path)) return INVALID_HANDLE_VALUE;

    HANDLE h = CreateFileW(
        path,
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
        nullptr
    );
    if (h == INVALID_HANDLE_VALUE) return INVALID_HANDLE_VALUE;

    LR_VIGEM_CHECK_VERSION chk = {};
    chk.Size = sizeof(chk);
    chk.Version = LR_VIGEM_COMMON_VERSION;
    if (!vigem_ioctl_overlapped(h, LR_IOCTL_VIGEM_CHECK_VERSION, &chk, sizeof(chk), 1000)) {
        CloseHandle(h);
        return INVALID_HANDLE_VALUE;
    }
    return h;
}

bool lr_win_vgamepad_check(char *err_buf, int32_t err_buf_len) {
    HANDLE h = open_vigem_bus();
    if (h == INVALID_HANDLE_VALUE) {
        lr_win_copy_utf8(
            err_buf,
            (size_t)(err_buf_len > 0 ? err_buf_len : 0),
            "未检测到 ViGEmBus 虚拟手柄驱动，请安装 ViGEmBus (https://github.com/nefarius/ViGEmBus/releases)"
        );
        return false;
    }
    CloseHandle(h);
    return true;
}

bool lr_win_vgamepad_update(const LRWinGamepadState *state) {
    if (!state) return false;
    int slot = (int)state->index;
    if (slot < 0 || slot >= LR_VIGEM_MAX_SLOTS) return false;
    ULONG serial = (ULONG)(slot + 1);

    AcquireSRWLockExclusive(&g_vigem_lock);
    if (g_vigem_handle == INVALID_HANDLE_VALUE) {
        g_vigem_handle = open_vigem_bus();
        if (g_vigem_handle == INVALID_HANDLE_VALUE) {
            ReleaseSRWLockExclusive(&g_vigem_lock);
            return false;
        }
    }
    if (!g_vigem_plugged[slot]) {
        LR_VIGEM_PLUGIN_TARGET plugin = {};
        plugin.Size = sizeof(plugin);
        plugin.SerialNo = serial;
        plugin.TargetType = 0; // Xbox360Wired
        if (!vigem_ioctl_overlapped(g_vigem_handle, LR_IOCTL_VIGEM_PLUGIN_TARGET, &plugin, sizeof(plugin), 2000)) {
            CloseHandle(g_vigem_handle);
            g_vigem_handle = INVALID_HANDLE_VALUE;
            for (int i = 0; i < LR_VIGEM_MAX_SLOTS; i++) g_vigem_plugged[i] = false;
            ReleaseSRWLockExclusive(&g_vigem_lock);
            return false;
        }
        LR_VIGEM_WAIT_DEVICE_READY wait_ready = {};
        wait_ready.Size = sizeof(wait_ready);
        wait_ready.SerialNo = serial;
        (void)vigem_ioctl_overlapped(g_vigem_handle, LR_IOCTL_VIGEM_WAIT_DEVICE_READY, &wait_ready, sizeof(wait_ready), 2000);
        g_vigem_plugged[slot] = true;
    }

    const uint16_t b = state->buttons;
    USHORT xb = 0;
    if (b & (1u << 0))  xb |= 0x1000; // A
    if (b & (1u << 1))  xb |= 0x2000; // B
    if (b & (1u << 2))  xb |= 0x4000; // X
    if (b & (1u << 3))  xb |= 0x8000; // Y
    if (b & (1u << 4))  xb |= 0x0100; // LB
    if (b & (1u << 5))  xb |= 0x0200; // RB
    if (b & (1u << 6))  xb |= 0x0020; // Back
    if (b & (1u << 7))  xb |= 0x0010; // Start
    if (b & (1u << 8))  xb |= 0x0400; // Guide
    if (b & (1u << 9))  xb |= 0x0040; // L3
    if (b & (1u << 10)) xb |= 0x0080; // R3
    if (b & (1u << 11)) xb |= 0x0001; // D-pad Up
    if (b & (1u << 12)) xb |= 0x0002; // D-pad Down
    if (b & (1u << 13)) xb |= 0x0004; // D-pad Left
    if (b & (1u << 14)) xb |= 0x0008; // D-pad Right

    LR_XUSB_SUBMIT_REPORT submit = {};
    submit.Size = sizeof(submit);
    submit.SerialNo = serial;
    submit.Report.wButtons = xb;
    submit.Report.bLeftTrigger = state->left_trigger;
    submit.Report.bRightTrigger = state->right_trigger;
    submit.Report.sThumbLX = state->left_stick_x;
    // Invert Y axis back from protocol/evdev (negative = up) to XUSB (positive = up).
    submit.Report.sThumbLY = neg_stick_i16(state->left_stick_y);
    submit.Report.sThumbRX = state->right_stick_x;
    submit.Report.sThumbRY = neg_stick_i16(state->right_stick_y);

    bool ok = vigem_ioctl_overlapped(g_vigem_handle, LR_IOCTL_XUSB_SUBMIT_REPORT, &submit, sizeof(submit), 200);
    if (!ok) {
        CloseHandle(g_vigem_handle);
        g_vigem_handle = INVALID_HANDLE_VALUE;
        for (int i = 0; i < LR_VIGEM_MAX_SLOTS; i++) g_vigem_plugged[i] = false;
    }
    ReleaseSRWLockExclusive(&g_vigem_lock);
    return ok;
}

void lr_win_vgamepad_release_all(void) {
    AcquireSRWLockExclusive(&g_vigem_lock);
    if (g_vigem_handle != INVALID_HANDLE_VALUE) {
        for (int i = 0; i < LR_VIGEM_MAX_SLOTS; i++) {
            if (g_vigem_plugged[i]) {
                LR_VIGEM_UNPLUG_TARGET unplug = {};
                unplug.Size = sizeof(unplug);
                unplug.SerialNo = (ULONG)(i + 1);
                (void)vigem_ioctl_overlapped(g_vigem_handle, LR_IOCTL_VIGEM_UNPLUG_TARGET, &unplug, sizeof(unplug), 1000);
                g_vigem_plugged[i] = false;
            }
        }
        CloseHandle(g_vigem_handle);
        g_vigem_handle = INVALID_HANDLE_VALUE;
    }
    ReleaseSRWLockExclusive(&g_vigem_lock);
}
