// Dear ImGui overlay for the TexMod2 D3D9 proxy.
//
// This file is TexMod2 code (MIT), not vendored. It provides a small C ABI the
// Rust proxy calls, wraps the vendored Dear ImGui + D3D9/Win32 backends, and
// builds an in-game texture explorer that mirrors the desktop "Textures" tab:
// a scrollable thumbnail grid (green frame on the selected cell) on the
// left, and a preview + hash/dims/format/captured labels + format combo + folder
// field + Extract buttons on the right.
//
// Every entry point is fail-open: on any failure it reports "not available" and
// the proxy simply skips the overlay, so a bug here can never crash the game.

#include <windows.h>
#include <d3d9.h>

#include "imgui.h"
#include "imgui_impl_dx9.h"
#include "imgui_impl_win32.h"

#include <cstdint>
#include <cstdio>
#include <cstring>

// The Win32 backend deliberately hides this declaration behind `#if 0` so its
// header need not pull in <windows.h>; the docs say to forward-declare it in
// the caller. We already include <windows.h> above, so declare it here.
extern LRESULT ImGui_ImplWin32_WndProcHandler(HWND hWnd, UINT msg, WPARAM wParam,
                                              LPARAM lParam);

// --- Model callbacks provided by the Rust proxy ----------------------------

extern "C" {
int t2_model_count(void);
int t2_model_info(int index, unsigned int* hash, unsigned int* w, unsigned int* h,
                  unsigned int* fmt, unsigned long long* time);
void* t2_model_thumb(unsigned int hash);
void* t2_model_preview(unsigned int hash);
unsigned int t2_model_selected(void);
void t2_model_select(unsigned int hash, int additive);
int t2_model_is_selected(unsigned int hash);
int t2_model_selected_count(void);
void t2_model_clear_selection(void);
void t2_model_extract_selection(const char* format, const char* dir, const char* name);
int t2_model_grid_scale(void);
void t2_model_set_grid_scale(int scale);
int t2_model_flag(unsigned int which);
void t2_model_set_flag(unsigned int which, int value);
void t2_model_select_range(unsigned int from, unsigned int to);
int t2_model_opacity(void);
void t2_model_set_opacity(int pct);
void t2_model_extract_selected(unsigned int hash, const char* format, const char* dir);
void t2_model_extract_all(const char* format, const char* dir);
void t2_model_reload(void);
const char* t2_model_format(void);
const char* t2_model_dir(void);
void t2_model_set_format(const char* format);
void t2_model_set_dir(const char* dir);
const char* t2_model_fmt_name(unsigned int fmt);
int t2_model_visible(void);
void t2_model_set_visible(int visible);
int t2_model_tint(void);
void t2_model_set_tint(int enabled);
void t2_model_log(const char* message);
// Viewport picking: freeze the frame and click a texture in it.
void t2_model_pick_begin(void);
void t2_model_pick_close(void);
int t2_model_pick_state(void);
const char* t2_model_pick_status(void);
void* t2_model_pick_image(unsigned int* w, unsigned int* h);
unsigned int t2_model_pick_at(int x, int y);
}

namespace {

bool g_ready = false;
bool g_active = false;
void* g_device = nullptr;
HWND g_hwnd = nullptr;
WNDPROC g_orig_wndproc = nullptr;
// Anchor for Shift+click range selection.
unsigned int g_anchor = 0;
// Whether the frozen-viewport picker window is open.
bool g_pick_window = false;
// The D3D9 device, for per-image sampler tweaks (nearest-neighbour previews).
IDirect3DDevice9* g_dx9_device = nullptr;

// ImGui's D3D9 backend samples textures with linear filtering. For a texture
// explorer we want the previews unfiltered (crisp pixels), so we flip sampler
// stage 0 to POINT around each image draw and back afterwards.
void t2_sampler_point(const ImDrawList*, const ImDrawCmd*) {
    if (g_dx9_device == nullptr) return;
    g_dx9_device->SetSamplerState(0, D3DSAMP_MINFILTER, D3DTEXF_POINT);
    g_dx9_device->SetSamplerState(0, D3DSAMP_MAGFILTER, D3DTEXF_POINT);
    g_dx9_device->SetSamplerState(0, D3DSAMP_MIPFILTER, D3DTEXF_NONE);
}

void t2_sampler_linear(const ImDrawList*, const ImDrawCmd*) {
    if (g_dx9_device == nullptr) return;
    g_dx9_device->SetSamplerState(0, D3DSAMP_MINFILTER, D3DTEXF_LINEAR);
    g_dx9_device->SetSamplerState(0, D3DSAMP_MAGFILTER, D3DTEXF_LINEAR);
    g_dx9_device->SetSamplerState(0, D3DSAMP_MIPFILTER, D3DTEXF_NONE);
}

bool is_mouse_msg(UINT m) {
    return (m >= WM_MOUSEFIRST && m <= WM_MOUSELAST) || m == WM_MOUSEWHEEL ||
           m == WM_MOUSEHWHEEL;
}

bool is_key_msg(UINT m) { return m >= WM_KEYFIRST && m <= WM_KEYLAST; }

// Take over the mouse while the overlay is up: route input to our window and
// keep the cursor inside it. Released on focus loss so alt-tab never traps it.
void grab_mouse() {
    if (g_hwnd == nullptr) return;
    SetCapture(g_hwnd);
    RECT rc;
    if (GetClientRect(g_hwnd, &rc)) {
        POINT tl = {rc.left, rc.top};
        POINT br = {rc.right, rc.bottom};
        ClientToScreen(g_hwnd, &tl);
        ClientToScreen(g_hwnd, &br);
        RECT clip = {tl.x, tl.y, br.x, br.y};
        ClipCursor(&clip);
    }
}

void release_mouse() {
    ReleaseCapture();
    ClipCursor(nullptr);
}

// Forward input to ImGui and swallow it only when ImGui wants the mouse/keyboard
// (so the game keeps receiving input whenever the cursor is not over the
// overlay). The rest of the time we chain straight to the game's own proc.
LRESULT CALLBACK t2_wndproc(HWND hWnd, UINT msg, WPARAM wParam, LPARAM lParam) {
    if (g_active) {
        // Take over the cursor while the overlay is up so the game does not
        // repaint/hide it or act on clicks that belong to us.
        if (msg == WM_SETCURSOR) {
            SetCursor(LoadCursorA(nullptr, IDC_ARROW));
            return TRUE;
        }
        if (msg == WM_KILLFOCUS) {
            release_mouse();
        } else if (msg == WM_SETFOCUS) {
            grab_mouse();
        }
    }
    if (g_active && g_ready) {
        ImGui_ImplWin32_WndProcHandler(hWnd, msg, wParam, lParam);
        const ImGuiIO& io = ImGui::GetIO();
        // While the overlay is up, block *all* mouse/raw input from reaching the
        // game (ImGui already consumed what it needs above).
        if (is_mouse_msg(msg) || msg == WM_INPUT) {
            return 0;
        }
        if (is_key_msg(msg) && io.WantCaptureKeyboard) {
            return 0;
        }
    }
    if (g_orig_wndproc) {
        return CallWindowProcW(g_orig_wndproc, hWnd, msg, wParam, lParam);
    }
    return DefWindowProcW(hWnd, msg, wParam, lParam);
}

// Format Unix seconds as HH:MM:SS (matches the desktop UI).
void hms(unsigned long long epoch, char* out, size_t n) {
    unsigned long long s = epoch % 86400ull;
    std::snprintf(out, n, "%02llu:%02llu:%02llu", s / 3600ull, (s % 3600ull) / 60ull,
                  s % 60ull);
}

// --- The explorer UI -------------------------------------------------------

void build_ui() {
    // The window is only drawn when the model says it is visible; ImGui does not
    // itself enforce an initial `p_open == false`, so we must skip Begin/End.
    if (t2_model_visible() == 0) {
        return;
    }

    const int count = t2_model_count();
    const unsigned int sel = t2_model_selected();

    const ImVec2 disp = ImGui::GetIO().DisplaySize;
    // Default to ~76% x 82% of the screen, centred. The user may move/resize.
    const float win_w = disp.x * 0.76f;
    const float win_h = disp.y * 0.82f;
    ImGui::SetNextWindowSize(ImVec2(win_w, win_h), ImGuiCond_FirstUseEver);
    ImGui::SetNextWindowPos(ImVec2(disp.x * 0.5f, disp.y * 0.5f), ImGuiCond_FirstUseEver,
                            ImVec2(0.5f, 0.5f));
    {
        int op = t2_model_opacity();
        float a = (float)op / 100.0f;
        if (a < 0.01f) a = 0.01f;
        ImGui::SetNextWindowBgAlpha(a);
    }
    bool open = true;
    if (!ImGui::Begin("TexMod2", &open, ImGuiWindowFlags_NoSavedSettings)) {
        ImGui::End();
        if (!open) t2_model_set_visible(0);
        return;
    }

    const int sel_count = t2_model_selected_count();
    ImGui::Text("%d textures", count);
    ImGui::SameLine();
    if (sel != 0) {
        ImGui::Text("| primary 0x%08X | %d selected", sel, sel_count);
    } else {
        ImGui::TextUnformatted("| click to select, Ctrl+click to add");
    }
    ImGui::SameLine(0.0f, 24.0f);
    int grid_pct = t2_model_grid_scale();
    ImGui::SetNextItemWidth(150.0f);
    if (ImGui::SliderInt("Grid size", &grid_pct, 50, 200, "%d%%")) {
        t2_model_set_grid_scale(grid_pct);
    }
    ImGui::SameLine();
    if (sel_count > 0 && ImGui::SmallButton("Clear selection")) {
        t2_model_clear_selection();
    }
    ImGui::Separator();

    const ImVec2 avail = ImGui::GetContentRegionAvail();
    const float left_w = (avail.x * 0.5f);

    // Left: thumbnail grid (virtualized by ImGui clipping; cells built lazily).
    ImGui::BeginChild("t2_grid", ImVec2(left_w, avail.y), ImGuiChildFlags_Borders);
    {
        // Uniform square slot, but each thumbnail keeps its texture's real
        // aspect ratio inside it (letterboxed), so a 512x128 texture reads as a
        // wide strip instead of being squashed into a square.
        const float spacing = 6.0f;
        const float slot = 84.0f * (float)t2_model_grid_scale() / 100.0f;
        float cell = slot - spacing;
        if (cell < 16.0f) cell = 16.0f;
        float inner_w = ImGui::GetContentRegionAvail().x;
        int ncols = (int)(inner_w / slot);
        if (ncols < 1) ncols = 1;

        ImGui::BeginChild("t2_grid_scroll", ImVec2(0.0f, 0.0f), ImGuiChildFlags_None);
        const int rows = (count + ncols - 1) / ncols;
        // ImGui is immediate-mode: "clipped" cells are not drawn, but the loop
        // body still runs. Build only the visible row range (637 textures -> a
        // handful of thumbnail requests instead of 637 per frame).
        ImGuiListClipper clipper;
        clipper.Begin(rows, slot);
        while (clipper.Step()) {
        for (int row = clipper.DisplayStart; row < clipper.DisplayEnd; ++row) {
            for (int col = 0; col < ncols; ++col) {
                const int i = row * ncols + col;
                if (i >= count) break;

                unsigned int hash = 0, w = 0, h = 0, fmt = 0;
                unsigned long long t = 0;
                if (!t2_model_info(i, &hash, &w, &h, &fmt, &t)) continue;

                if (col != 0) ImGui::SameLine(0.0f, spacing);
                ImGui::PushID(i);

                const bool selected = t2_model_is_selected(hash) != 0;
                void* tex = t2_model_thumb(hash);
                const ImVec2 p0 = ImGui::GetCursorScreenPos();
                const ImVec2 p1(p0.x + cell, p0.y + cell);
                const bool clicked = ImGui::InvisibleButton("cell", ImVec2(cell, cell));
                const bool hovered = ImGui::IsItemHovered();
                ImDrawList* dl = ImGui::GetWindowDrawList();
                dl->AddRectFilled(p0, p1, IM_COL32(28, 28, 28, 255), 2.0f);
                // Fit the texture inside the cell at its real aspect ratio.
                float iw = 0.0f, ih = 0.0f;
                if (w > 0 && h > 0) {
                    const float s = cell / (float)(w > h ? w : h);
                    iw = (float)w * s;
                    ih = (float)h * s;
                }
                if (tex && iw > 0.0f) {
                    const ImVec2 i0(p0.x + (cell - iw) * 0.5f, p0.y + (cell - ih) * 0.5f);
                    // Nearest-neighbour so thumbnails aren't blurred.
                    dl->AddCallback(t2_sampler_point, nullptr);
                    dl->AddImage((ImTextureID)(uintptr_t)tex, i0,
                                 ImVec2(i0.x + iw, i0.y + ih));
                    dl->AddCallback(t2_sampler_linear, nullptr);
                } else if (iw > 0.0f) {
                    // No preview: outline the texture's shape so the cell still
                    // shows how wide or tall it is.
                    const ImVec2 i0(p0.x + (cell - iw) * 0.5f, p0.y + (cell - ih) * 0.5f);
                    dl->AddRect(i0, ImVec2(i0.x + iw, i0.y + ih), IM_COL32(90, 90, 90, 255));
                }
                const ImU32 border = selected ? IM_COL32(0, 255, 0, 255)
                                      : hovered ? IM_COL32(173, 216, 230, 255)
                                                : IM_COL32(70, 70, 70, 255);
                dl->AddRect(p0, p1, border, 2.0f, 0, selected ? 2.0f : 1.0f);

                if (hovered) {
                    if (tex) {
                        ImGui::SetTooltip("0x%08X  %ux%u  %s", hash, w, h,
                                          t2_model_fmt_name(fmt));
                    } else {
                        ImGui::SetTooltip("0x%08X  %ux%u  %s\n(no captured preview)", hash, w,
                                          h, t2_model_fmt_name(fmt));
                    }
                }
                if (clicked) {
                    const ImGuiIO& io2 = ImGui::GetIO();
                    if (io2.KeyShift && g_anchor != 0) {
                        t2_model_select_range(g_anchor, hash);
                    } else {
                        // Ctrl+click adds/removes; plain click selects just this.
                        t2_model_select(hash, io2.KeyCtrl ? 1 : 0);
                        g_anchor = hash;
                    }
                }

                ImGui::PopID();
            }
        }
        }
        // Reserve the bottom item-spacing so the final row is not clipped by
        // the child's border/scroll region.
        ImGui::Dummy(ImVec2(0.0f, spacing));
        ImGui::EndChild();
    }
    ImGui::EndChild();

    ImGui::SameLine();

    // Right: preview + extraction controls (mirrors the desktop detail pane).
    ImGui::BeginChild("t2_detail", ImVec2(0.0f, avail.y), ImGuiChildFlags_Borders);
    {
        if (sel != 0) {
            unsigned int w = 0, h = 0, fmt = 0;
            unsigned long long t = 0;
            for (int i = 0; i < count; ++i) {
                unsigned int hh = 0, hw = 0, hh2 = 0, hf = 0;
                unsigned long long ht = 0;
                if (t2_model_info(i, &hh, &hw, &hh2, &hf, &ht) && hh == sel) {
                    w = hw;
                    h = hh2;
                    fmt = hf;
                    t = ht;
                    break;
                }
            }
            void* tex = t2_model_preview(sel);
            if (tex && w > 0 && h > 0) {
                float s = 256.0f / (float)(w > h ? w : h);
                if (s > 1.0f) s = 1.0f;
                ImGui::GetWindowDrawList()->AddCallback(t2_sampler_point, nullptr);
                ImGui::Image((ImTextureID)(uintptr_t)tex,
                             ImVec2((float)w * s, (float)h * s));
                ImGui::GetWindowDrawList()->AddCallback(t2_sampler_linear, nullptr);
            } else {
                ImGui::Dummy(ImVec2(256.0f, 256.0f));
            }
            ImGui::Text("0x%08X", sel);
            ImGui::Text("%ux%u  %s", w, h, t2_model_fmt_name(fmt));
            char tb[16];
            hms(t, tb, sizeof tb);
            ImGui::Text("captured %s", tb);
        } else {
            ImGui::TextUnformatted("Click a texture to preview it.");
        }

        ImGui::Separator();

        static const char* kFormats[] = {"dds", "png", "bmp", "tga", "jpg"};
        const int kFormatCount = 5;
        const char* cur_fmt = t2_model_format();
        int cur = 0;
        for (int i = 0; i < kFormatCount; ++i) {
            if (std::strcmp(cur_fmt, kFormats[i]) == 0) cur = i;
        }

        ImGui::SetNextItemWidth(120.0f);
        if (ImGui::BeginCombo("Format", kFormats[cur])) {
            for (int i = 0; i < kFormatCount; ++i) {
                const bool selected = (i == cur);
                if (ImGui::Selectable(kFormats[i], selected)) {
                    t2_model_set_format(kFormats[i]);
                }
                if (selected) ImGui::SetItemDefaultFocus();
            }
            ImGui::EndCombo();
        }

        static char folder[512];
        static bool folder_init = false;
        if (!folder_init) {
            std::strncpy(folder, t2_model_dir(), sizeof(folder) - 1);
            folder[sizeof(folder) - 1] = '\0';
            folder_init = true;
        }
        ImGui::SameLine();
        ImGui::SetNextItemWidth(-1.0f);
        if (ImGui::InputTextWithHint("##folder", "output folder", folder, sizeof(folder))) {
            t2_model_set_dir(folder);
        }

        static char exname[256];
        ImGui::SetNextItemWidth(-1.0f);
        ImGui::InputTextWithHint("##exname", "file name for a single export (optional)", exname,
                                 sizeof(exname));

        ImGui::Separator();
        bool tint = t2_model_tint() != 0;
        if (ImGui::Checkbox("Highlight primary in-game (green)", &tint)) {
            t2_model_set_tint(tint ? 1 : 0);
        }
        ImGui::Separator();
        ImGui::TextUnformatted("Overlay settings");
        bool f_drawn = t2_model_flag(0) != 0;
        if (ImGui::Checkbox("Filter to drawn (*)", &f_drawn)) {
            t2_model_set_flag(0, f_drawn ? 1 : 0);
        }
        int op = t2_model_opacity();
        ImGui::SetNextItemWidth(160.0f);
        if (ImGui::SliderInt("Overlay opacity %", &op, 1, 100)) {
            t2_model_set_opacity(op);
        }
        bool f_save = t2_model_flag(2) != 0;
        if (ImGui::Checkbox("Save all textures", &f_save)) {
            t2_model_set_flag(2, f_save ? 1 : 0);
        }
        bool f_test = t2_model_flag(3) != 0;
        if (ImGui::Checkbox("Test pattern (debug)", &f_test)) {
            t2_model_set_flag(3, f_test ? 1 : 0);
        }
        if (sel_count == 0) ImGui::BeginDisabled();
        char exbtn[64];
        std::snprintf(exbtn, sizeof(exbtn), "Extract selected (%d)", sel_count);
        if (ImGui::Button(exbtn)) {
            t2_model_extract_selection(t2_model_format(), t2_model_dir(), exname);
        }
        if (sel_count == 0) ImGui::EndDisabled();
        ImGui::SameLine();
        if (ImGui::Button("Extract all (filtered)")) {
            t2_model_extract_all(t2_model_format(), t2_model_dir());
        }
        ImGui::SameLine();
        if (ImGui::Button("Reload packages")) {
            t2_model_reload();
        }
        ImGui::SameLine();
        if (ImGui::Button("Freeze viewport")) {
            t2_model_pick_begin();
            g_pick_window = true;
        }
    }
    ImGui::EndChild();

    ImGui::End();
    if (!open) t2_model_set_visible(0);

    // Frozen viewport picker: a separate window with the captured frame; a click
    // on the image selects the texture that is visible at that pixel.
    if (g_pick_window) {
        if (t2_model_pick_state() == 0) {
            g_pick_window = false;
        } else {
            ImGui::SetNextWindowSize(ImVec2(760.0f, 560.0f), ImGuiCond_Always);
            if (ImGui::Begin("Frozen viewport (click a texture)", &g_pick_window,
                             ImGuiWindowFlags_NoCollapse | ImGuiWindowFlags_NoResize)) {
                ImGui::TextUnformatted(t2_model_pick_status());
                if (ImGui::Button("Re-scan")) {
                    t2_model_pick_begin();
                }
                ImGui::SameLine();
                if (ImGui::Button("Close")) {
                    t2_model_pick_close();
                    g_pick_window = false;
                }
                unsigned int pw = 0, ph = 0;
                void* img = t2_model_pick_image(&pw, &ph);
                if (img != nullptr && pw > 0 && ph > 0) {
                    const ImVec2 avail = ImGui::GetContentRegionAvail();
                    float s = avail.x / (float)pw;
                    const float sy = avail.y / (float)ph;
                    if (sy < s) s = sy;
                    if (s <= 0.0f) s = 0.01f;
                    const ImVec2 size((float)pw * s, (float)ph * s);
                    const ImVec2 origin = ImGui::GetCursorScreenPos();
                    ImGui::Image((ImTextureID)(uintptr_t)img, size);
                    const ImVec2 m = ImGui::GetIO().MousePos;
                    const bool inside = m.x >= origin.x && m.y >= origin.y &&
                                        m.x < origin.x + size.x && m.y < origin.y + size.y;
                    if (inside && ImGui::IsMouseClicked(0)) {
                        const int x = (int)((m.x - origin.x) / s);
                        const int y = (int)((m.y - origin.y) / s);
                        const unsigned int hash = t2_model_pick_at(x, y);
                        if (hash != 0) {
                            t2_model_select(hash, ImGui::GetIO().KeyCtrl ? 1 : 0);
                        }
                    }
                }
            }
            ImGui::End();
        }
    }
}

}  // namespace

// --- C ABI used by the Rust proxy ------------------------------------------

extern "C" {

int t2_imgui_init(void* device, void* hwnd) {
    if (g_ready) return 1;
    if (device == nullptr || hwnd == nullptr) return 0;
    try {
        IMGUI_CHECKVERSION();
        ImGui::CreateContext();
        ImGuiIO& io = ImGui::GetIO();
        io.IniFilename = nullptr;  // never write imgui.ini next to the game
        io.LogFilename = nullptr;

        ImFontConfig fc;
        fc.SizePixels = 15.0f;
        io.Fonts->AddFontDefault(&fc);
        ImGui::StyleColorsDark();

        if (!ImGui_ImplWin32_Init((HWND)hwnd)) {
            ImGui::DestroyContext();
            return 0;
        }
        if (!ImGui_ImplDX9_Init((IDirect3DDevice9*)device)) {
            ImGui_ImplWin32_Shutdown();
            ImGui::DestroyContext();
            return 0;
        }

        g_device = device;
        g_dx9_device = (IDirect3DDevice9*)device;
        g_hwnd = (HWND)hwnd;
        g_orig_wndproc =
            (WNDPROC)SetWindowLongPtrW(g_hwnd, GWLP_WNDPROC, (LONG_PTR)t2_wndproc);
        g_ready = true;
        return 1;
    } catch (...) {
        g_ready = false;
        return 0;
    }
}

void t2_imgui_shutdown(void) {
    if (!g_ready) return;
    try {
        if (g_active) {
            release_mouse();
            g_active = false;
        }
        if (g_hwnd && g_orig_wndproc) {
            SetWindowLongPtrW(g_hwnd, GWLP_WNDPROC, (LONG_PTR)g_orig_wndproc);
        }
        ImGui_ImplDX9_Shutdown();
        ImGui_ImplWin32_Shutdown();
        ImGui::DestroyContext();
    } catch (...) {
    }
    g_ready = false;
    g_active = false;
    g_orig_wndproc = nullptr;
    g_hwnd = nullptr;
    g_device = nullptr;
}

void t2_imgui_set_active(int active) {
    const bool a = (active != 0);
    if (a == g_active) return;
    g_active = a;
    if (a) {
        grab_mouse();
    } else {
        release_mouse();
    }
}

// Drop default-pool device objects so they are rebuilt after a device reset.
void t2_imgui_invalidate(void) {
    if (!g_ready) return;
    try {
        ImGui_ImplDX9_InvalidateDeviceObjects();
    } catch (...) {
    }
}

void t2_imgui_frame_begin(void) {
    if (!g_ready) return;
    ImGui::GetIO().MouseDrawCursor = g_active;
    ImGui_ImplDX9_NewFrame();
    ImGui_ImplWin32_NewFrame();
    ImGui::NewFrame();
}

void t2_imgui_draw(void) {
    if (!g_ready) return;
    try {
        build_ui();
    } catch (...) {
    }
}

void t2_imgui_frame_end(void* /*device*/) {
    if (!g_ready) return;
    ImGui::Render();
    ImDrawData* dd = ImGui::GetDrawData();
    ImGui_ImplDX9_RenderDrawData(dd);
    static bool logged = false;
    if (!logged && dd != nullptr) {
        logged = true;
        char buf[160];
        std::snprintf(buf, sizeof(buf), "imgui: first frame cmd_lists=%d vtx=%d idx=%d",
                      dd->CmdListsCount, dd->TotalVtxCount, dd->TotalIdxCount);
        t2_model_log(buf);
    }
}

int t2_imgui_available(void) { return g_ready ? 1 : 0; }

}  // extern "C"
