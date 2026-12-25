#include "win32_window.h"

#include <dwmapi.h>
#include <flutter_windows.h>

#include <algorithm>

#include "resource.h"

namespace {

/// Window attribute that enables dark mode window decorations.
///
/// Redefined in case the developer's machine has a Windows SDK older than
/// version 10.0.22000.0.
/// See: https://docs.microsoft.com/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute
#ifndef DWMWA_USE_IMMERSIVE_DARK_MODE
#define DWMWA_USE_IMMERSIVE_DARK_MODE 20
#endif

constexpr const wchar_t kWindowClassName[] = L"FLUTTER_RUNNER_WIN32_WINDOW";

/// Registry key for app theme preference.
///
/// A value of 0 indicates apps should use dark mode. A non-zero or missing
/// value indicates apps should use light mode.
constexpr const wchar_t kGetPreferredBrightnessRegKey[] =
  L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
constexpr const wchar_t kGetPreferredBrightnessRegValue[] = L"AppsUseLightTheme";

// The number of Win32Window objects that currently exist.
static int g_active_window_count = 0;

using EnableNonClientDpiScaling = BOOL __stdcall(HWND hwnd);

// Scale helper to convert logical scaler values to physical using passed in
// scale factor
int Scale(int source, double scale_factor) {
  return static_cast<int>(source * scale_factor);
}

// Dynamically loads the |EnableNonClientDpiScaling| from the User32 module.
// This API is only needed for PerMonitor V1 awareness mode.
void EnableFullDpiSupportIfAvailable(HWND hwnd) {
  HMODULE user32_module = LoadLibraryA("User32.dll");
  if (!user32_module) {
    return;
  }
  auto enable_non_client_dpi_scaling =
      reinterpret_cast<EnableNonClientDpiScaling*>(
          GetProcAddress(user32_module, "EnableNonClientDpiScaling"));
  if (enable_non_client_dpi_scaling != nullptr) {
    enable_non_client_dpi_scaling(hwnd);
  }
  FreeLibrary(user32_module);
}

}  // namespace

// Manages the Win32Window's window class registration.
class WindowClassRegistrar {
 public:
  ~WindowClassRegistrar() = default;

  // Returns the singleton registrar instance.
  static WindowClassRegistrar* GetInstance() {
    if (!instance_) {
      instance_ = new WindowClassRegistrar();
    }
    return instance_;
  }

  // Returns the name of the window class, registering the class if it hasn't
  // previously been registered.
  const wchar_t* GetWindowClass();

  // Unregisters the window class. Should only be called if there are no
  // instances of the window.
  void UnregisterWindowClass();

 private:
  WindowClassRegistrar() = default;

  static WindowClassRegistrar* instance_;

  bool class_registered_ = false;
};

WindowClassRegistrar* WindowClassRegistrar::instance_ = nullptr;

const wchar_t* WindowClassRegistrar::GetWindowClass() {
  if (!class_registered_) {
    WNDCLASS window_class{};
    window_class.hCursor = LoadCursor(nullptr, IDC_ARROW);
    window_class.lpszClassName = kWindowClassName;
    window_class.style = CS_HREDRAW | CS_VREDRAW;
    window_class.cbClsExtra = 0;
    window_class.cbWndExtra = 0;
    window_class.hInstance = GetModuleHandle(nullptr);
    window_class.hIcon =
        LoadIcon(window_class.hInstance, MAKEINTRESOURCE(IDI_APP_ICON));
    window_class.hbrBackground = 0;
    window_class.lpszMenuName = nullptr;
    window_class.lpfnWndProc = Win32Window::WndProc;
    RegisterClass(&window_class);
    class_registered_ = true;
  }
  return kWindowClassName;
}

void WindowClassRegistrar::UnregisterWindowClass() {
  UnregisterClass(kWindowClassName, nullptr);
  class_registered_ = false;
}

Win32Window::Win32Window() {
  ++g_active_window_count;
}

Win32Window::~Win32Window() {
  --g_active_window_count;
  Destroy();
}

bool Win32Window::Create(const std::wstring& title,
                         const Point& origin,
                         const Size& size) {
  Destroy();

  const wchar_t* window_class =
      WindowClassRegistrar::GetInstance()->GetWindowClass();

  const POINT target_point = {static_cast<LONG>(origin.x),
                              static_cast<LONG>(origin.y)};
  HMONITOR monitor = MonitorFromPoint(target_point, MONITOR_DEFAULTTONEAREST);
  UINT dpi = FlutterDesktopGetDpiForMonitor(monitor);
  double scale_factor = dpi / 96.0;

  int scaled_x = Scale(origin.x, scale_factor);
  int scaled_y = Scale(origin.y, scale_factor);
  int scaled_w = Scale(size.width, scale_factor);
  int scaled_h = Scale(size.height, scale_factor);

  MONITORINFO monitor_info{};
  monitor_info.cbSize = sizeof(monitor_info);
  if (GetMonitorInfo(monitor, &monitor_info)) {
    const RECT& work = monitor_info.rcWork;
    const int work_w = static_cast<int>(work.right - work.left);
    const int work_h = static_cast<int>(work.bottom - work.top);
    const int max_w = (work_w * 95) / 100;
    const int max_h = (work_h * 95) / 100;
    if (max_w > 0 && scaled_w > max_w) {
      scaled_w = max_w;
    }
    if (max_h > 0 && scaled_h > max_h) {
      scaled_h = max_h;
    }
    const int min_x = static_cast<int>(work.left);
    const int min_y = static_cast<int>(work.top);
    const int max_x = static_cast<int>(work.right) - scaled_w;
    const int max_y = static_cast<int>(work.bottom) - scaled_h;
    if (scaled_x < min_x) {
      scaled_x = min_x;
    } else if (max_x >= min_x && scaled_x > max_x) {
      scaled_x = max_x;
    }
    if (scaled_y < min_y) {
      scaled_y = min_y;
    } else if (max_y >= min_y && scaled_y > max_y) {
      scaled_y = max_y;
    }
  }

  HWND window = CreateWindow(
      window_class, title.c_str(), WS_OVERLAPPEDWINDOW,
      scaled_x, scaled_y, scaled_w, scaled_h,
      nullptr, nullptr, GetModuleHandle(nullptr), this);

  if (!window) {
    return false;
  }

  UpdateTheme(window);

  return OnCreate();
}

bool Win32Window::Show() {
  const bool shown = ShowWindow(window_handle_, SW_SHOWMAXIMIZED) != FALSE;
  SyncChildContent(true);
  StartChildVisibilityWatchdog(30);
  return shown;
}

// static
LRESULT CALLBACK Win32Window::WndProc(HWND const window,
                                      UINT const message,
                                      WPARAM const wparam,
                                      LPARAM const lparam) noexcept {
  if (message == WM_NCCREATE) {
    auto window_struct = reinterpret_cast<CREATESTRUCT*>(lparam);
    SetWindowLongPtr(window, GWLP_USERDATA,
                     reinterpret_cast<LONG_PTR>(window_struct->lpCreateParams));

    auto that = static_cast<Win32Window*>(window_struct->lpCreateParams);
    EnableFullDpiSupportIfAvailable(window);
    that->window_handle_ = window;
  } else if (Win32Window* that = GetThisFromHandle(window)) {
    return that->MessageHandler(window, message, wparam, lparam);
  }

  return DefWindowProc(window, message, wparam, lparam);
}

LRESULT
Win32Window::MessageHandler(HWND hwnd,
                            UINT const message,
                            WPARAM const wparam,
                            LPARAM const lparam) noexcept {
  switch (message) {
    case WM_NCCALCSIZE: {
      if (wparam == TRUE) {
        auto* params = reinterpret_cast<NCCALCSIZE_PARAMS*>(lparam);
        if (IsZoomed(hwnd) != FALSE) {
          HMONITOR monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
          MONITORINFO mi = {};
          mi.cbSize = sizeof(mi);
          if (GetMonitorInfo(monitor, &mi) != FALSE) {
            params->rgrc[0] = mi.rcWork;
          }
        }
        return 0;
      }
      return 0;
    }

    case WM_GETMINMAXINFO: {
      auto* mmi = reinterpret_cast<MINMAXINFO*>(lparam);
      const UINT dpi = FlutterDesktopGetDpiForHWND(hwnd);
      const double scale = dpi / 96.0;
      mmi->ptMinTrackSize.x = static_cast<LONG>(640.0 * scale);
      mmi->ptMinTrackSize.y = static_cast<LONG>(480.0 * scale);
      return 0;
    }

    case WM_NCHITTEST: {
      if (IsZoomed(hwnd) != FALSE) {
        return HTCLIENT;
      }
      RECT wr = {};
      GetWindowRect(hwnd, &wr);
      const LONG x = static_cast<LONG>(static_cast<short>(LOWORD(lparam)));
      const LONG y = static_cast<LONG>(static_cast<short>(HIWORD(lparam)));
      const UINT dpi = FlutterDesktopGetDpiForHWND(hwnd);
      const LONG border = std::max<LONG>(6, static_cast<LONG>(7.0 * (dpi / 96.0)));
      const bool left = x < wr.left + border;
      const bool right = x >= wr.right - border;
      const bool top = y < wr.top + border;
      const bool bottom = y >= wr.bottom - border;
      if (top && left) return HTTOPLEFT;
      if (top && right) return HTTOPRIGHT;
      if (bottom && left) return HTBOTTOMLEFT;
      if (bottom && right) return HTBOTTOMRIGHT;
      if (top) return HTTOP;
      if (bottom) return HTBOTTOM;
      if (left) return HTLEFT;
      if (right) return HTRIGHT;
      return HTCLIENT;
    }

    case WM_DESTROY:
      KillTimer(hwnd, kChildVisibilityWatchdogTimerId);
      child_watchdog_ticks_remaining_ = 0;
      window_handle_ = nullptr;
      Destroy();
      if (quit_on_close_) {
        PostQuitMessage(0);
      }
      return 0;

    case WM_TIMER:
      if (wparam == kChildVisibilityWatchdogTimerId) {
        SyncChildContent(false);
        if (child_watchdog_ticks_remaining_ > 0) {
          --child_watchdog_ticks_remaining_;
        }
        if (child_watchdog_ticks_remaining_ <= 0) {
          KillTimer(hwnd, kChildVisibilityWatchdogTimerId);
        }
        return 0;
      }
      break;

    case WM_DPICHANGED: {
      auto newRectSize = reinterpret_cast<RECT*>(lparam);
      LONG newWidth = newRectSize->right - newRectSize->left;
      LONG newHeight = newRectSize->bottom - newRectSize->top;

      SetWindowPos(hwnd, nullptr, newRectSize->left, newRectSize->top, newWidth,
                   newHeight, SWP_NOZORDER | SWP_NOACTIVATE);
      SyncChildContent(true);
      StartChildVisibilityWatchdog(8);

      return 0;
    }
    case WM_SIZE:
      SyncChildContent(true);
      return 0;

    case WM_WINDOWPOSCHANGED:
      SyncChildContent(false);
      if (IsWindowVisible(hwnd) != FALSE) {
        StartChildVisibilityWatchdog(8);
      }
      break;

    case WM_SHOWWINDOW:
      if (wparam == TRUE) {
        SyncChildContent(true);
        StartChildVisibilityWatchdog(20);
      }
      break;

    case WM_EXITSIZEMOVE:
    case WM_DISPLAYCHANGE:
      SyncChildContent(true);
      StartChildVisibilityWatchdog(8);
      break;

    case WM_ACTIVATE:
      if (child_content_ != nullptr) {
        SetFocus(child_content_);
        if (LOWORD(wparam) != WA_INACTIVE) {
          SyncChildContent(false);
        }
      }
      return 0;

    case WM_PAINT:
      if (child_content_ != nullptr && IsWindowVisible(hwnd) != FALSE &&
          ((GetWindowLongPtr(child_content_, GWL_STYLE) & WS_VISIBLE) == 0)) {
        SyncChildContent(true);
      }
      break;

    case WM_DWMCOLORIZATIONCOLORCHANGED:
      UpdateTheme(hwnd);
      return 0;
  }

  return DefWindowProc(window_handle_, message, wparam, lparam);
}

void Win32Window::Destroy() {
  OnDestroy();

  if (window_handle_) {
    DestroyWindow(window_handle_);
    window_handle_ = nullptr;
  }
  if (g_active_window_count == 0) {
    WindowClassRegistrar::GetInstance()->UnregisterWindowClass();
  }
}

Win32Window* Win32Window::GetThisFromHandle(HWND const window) noexcept {
  return reinterpret_cast<Win32Window*>(
      GetWindowLongPtr(window, GWLP_USERDATA));
}

// static
LRESULT CALLBACK Win32Window::ChildWndProc(HWND const window,
                                           UINT const message,
                                           WPARAM const wparam,
                                           LPARAM const lparam) noexcept {
  auto* self = reinterpret_cast<Win32Window*>(
      GetPropW(window, L"PhotonMeteorWin32Parent"));
  WNDPROC orig = self ? self->child_orig_wndproc_ : nullptr;
  if (message == WM_NCHITTEST && self != nullptr &&
      self->window_handle_ != nullptr &&
      IsZoomed(self->window_handle_) == FALSE) {
    RECT wr = {};
    if (GetWindowRect(self->window_handle_, &wr) != FALSE) {
      const LONG x = static_cast<LONG>(static_cast<short>(LOWORD(lparam)));
      const LONG y = static_cast<LONG>(static_cast<short>(HIWORD(lparam)));
      const UINT dpi = FlutterDesktopGetDpiForHWND(self->window_handle_);
      const LONG border = std::max<LONG>(6, static_cast<LONG>(7.0 * (dpi / 96.0)));
      if (x < wr.left + border || x >= wr.right - border ||
          y < wr.top + border || y >= wr.bottom - border) {
        return HTTRANSPARENT;
      }
    }
  }
  if (message == WM_NCDESTROY && self != nullptr) {
    RemovePropW(window, L"PhotonMeteorWin32Parent");
    if (orig != nullptr) {
      SetWindowLongPtr(window, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(orig));
    }
    self->child_orig_wndproc_ = nullptr;
  }
  if (orig != nullptr) {
    return CallWindowProc(orig, window, message, wparam, lparam);
  }
  return DefWindowProc(window, message, wparam, lparam);
}

void Win32Window::SetChildContent(HWND content) {
  if (child_content_ != nullptr && child_orig_wndproc_ != nullptr) {
    RemovePropW(child_content_, L"PhotonMeteorWin32Parent");
    SetWindowLongPtr(child_content_, GWLP_WNDPROC,
                     reinterpret_cast<LONG_PTR>(child_orig_wndproc_));
    child_orig_wndproc_ = nullptr;
  }
  child_content_ = content;
  SetParent(content, window_handle_);
  if (child_content_ != nullptr) {
    SetPropW(child_content_, L"PhotonMeteorWin32Parent",
             reinterpret_cast<HANDLE>(this));
    child_orig_wndproc_ = reinterpret_cast<WNDPROC>(SetWindowLongPtr(
        child_content_, GWLP_WNDPROC,
        reinterpret_cast<LONG_PTR>(Win32Window::ChildWndProc)));
  }
  ShowWindow(child_content_, SW_SHOWNA);
  SyncChildContent(true);

  SetFocus(child_content_);
}

void Win32Window::StartChildVisibilityWatchdog(int ticks) {
  if (window_handle_ == nullptr || ticks <= 0) {
    return;
  }
  child_watchdog_ticks_remaining_ =
      std::max(child_watchdog_ticks_remaining_, ticks);
  SetTimer(window_handle_, kChildVisibilityWatchdogTimerId, 100, nullptr);
}

bool Win32Window::SyncChildContent(bool force_redraw) {
  if (window_handle_ == nullptr || child_content_ == nullptr ||
      IsIconic(window_handle_) != FALSE) {
    return false;
  }

  RECT rect = GetClientArea();
  const int width = static_cast<int>(rect.right - rect.left);
  const int height = static_cast<int>(rect.bottom - rect.top);
  if (width <= 0 || height <= 0) {
    return false;
  }

  const bool parent_visible = IsWindowVisible(window_handle_) != FALSE;
  const LONG_PTR style = GetWindowLongPtr(child_content_, GWL_STYLE);
  const bool child_hidden = (style & WS_VISIBLE) == 0;
  bool restored = false;
  if (parent_visible && child_hidden) {
    ShowWindow(child_content_, SW_SHOWNA);
    restored = true;
  }

  RECT child_rect{};
  bool size_mismatch = false;
  if (GetWindowRect(child_content_, &child_rect) != FALSE) {
    MapWindowPoints(HWND_DESKTOP, window_handle_,
                    reinterpret_cast<LPPOINT>(&child_rect), 2);
    size_mismatch = child_rect.left != rect.left ||
                    child_rect.top != rect.top ||
                    child_rect.right != rect.right ||
                    child_rect.bottom != rect.bottom;
  } else {
    size_mismatch = true;
  }

  if (restored || size_mismatch) {
    MoveWindow(child_content_, rect.left, rect.top, width, height, TRUE);
  }
  if (restored || size_mismatch || force_redraw) {
    RedrawWindow(child_content_, nullptr, nullptr,
                 RDW_INVALIDATE | RDW_UPDATENOW);
    OnChildContentRestored();
    return true;
  }
  return false;
}

RECT Win32Window::GetClientArea() {
  RECT frame;
  GetClientRect(window_handle_, &frame);
  return frame;
}

HWND Win32Window::GetHandle() {
  return window_handle_;
}

void Win32Window::SetQuitOnClose(bool quit_on_close) {
  quit_on_close_ = quit_on_close;
}

bool Win32Window::OnCreate() {
  // No-op; provided for subclasses.
  return true;
}

void Win32Window::OnDestroy() {
  // No-op; provided for subclasses.
}

void Win32Window::OnChildContentRestored() {
  // No-op; provided for subclasses.
}

void Win32Window::UpdateTheme(HWND const window) {
  DWORD light_mode;
  DWORD light_mode_size = sizeof(light_mode);
  LSTATUS result = RegGetValue(HKEY_CURRENT_USER, kGetPreferredBrightnessRegKey,
                               kGetPreferredBrightnessRegValue,
                               RRF_RT_REG_DWORD, nullptr, &light_mode,
                               &light_mode_size);

  if (result == ERROR_SUCCESS) {
    BOOL enable_dark_mode = light_mode == 0;
    DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE,
                          &enable_dark_mode, sizeof(enable_dark_mode));
  }
}
