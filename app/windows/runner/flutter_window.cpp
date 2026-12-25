#include "flutter_window.h"

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>
#include <shellapi.h>
#include <wincodec.h>
#include <wrl/client.h>

#include <cstdio>
#include <fstream>
#include <optional>
#include <string>
#include <utility>
#include <vector>

#include "flutter/generated_plugin_registrant.h"

namespace {

std::wstring Utf8ToWide(const std::string& utf8) {
  if (utf8.empty()) return std::wstring();
  int len = MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(),
                                static_cast<int>(utf8.size()), nullptr, 0);
  if (len <= 0) return std::wstring();
  std::wstring out(static_cast<size_t>(len), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(), static_cast<int>(utf8.size()),
                      &out[0], len);
  return out;
}

bool DecodeHeicToPngWic(const std::string& src_utf8,
                        const std::string& dest_utf8,
                        std::string* err_out) {
  using Microsoft::WRL::ComPtr;
  HRESULT hr_init = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  bool did_init = SUCCEEDED(hr_init);
  if (FAILED(hr_init) && hr_init != RPC_E_CHANGED_MODE) {
    if (err_out) *err_out = "COM initialization failed";
    return false;
  }

  auto cleanup = [&]() {
    if (did_init) CoUninitialize();
  };

  ComPtr<IWICImagingFactory> factory;
  HRESULT hr = CoCreateInstance(CLSID_WICImagingFactory, nullptr,
                                CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&factory));
  if (FAILED(hr)) {
    if (err_out) *err_out = "Failed to create WIC imaging factory";
    cleanup();
    return false;
  }

  std::wstring src_w = Utf8ToWide(src_utf8);
  std::wstring dest_w = Utf8ToWide(dest_utf8);

  ComPtr<IWICBitmapDecoder> decoder;
  hr = factory->CreateDecoderFromFilename(
      src_w.c_str(), nullptr, GENERIC_READ, WICDecodeMetadataCacheOnDemand,
      &decoder);
  if (FAILED(hr)) {
    if (err_out) {
      *err_out =
          "Windows WIC could not decode HEIC/HEIF/AVIF file. Please ensure "
          "Microsoft HEIF Image Extensions (or AV1 Video Extension for AVIF) are installed.";
    }
    cleanup();
    return false;
  }

  ComPtr<IWICBitmapFrameDecode> frame;
  hr = decoder->GetFrame(0, &frame);
  if (FAILED(hr)) {
    if (err_out) *err_out = "Failed to get HEIC image frame";
    cleanup();
    return false;
  }

  // Respect EXIF orientation if present via WIC metadata query reader
  ComPtr<IWICBitmapSource> oriented_src = frame;
  ComPtr<IWICMetadataQueryReader> meta_reader;
  if (SUCCEEDED(frame->GetMetadataQueryReader(&meta_reader))) {
    PROPVARIANT prop;
    PropVariantInit(&prop);
    if (SUCCEEDED(meta_reader->GetMetadataByName(L"System.Photo.Orientation",
                                                 &prop)) &&
        prop.vt == VT_UI2) {
      WICBitmapTransformOptions opt = WICBitmapTransformRotate0;
      switch (prop.uiVal) {
        case 2: opt = WICBitmapTransformFlipHorizontal; break;
        case 3: opt = WICBitmapTransformRotate180; break;
        case 4: opt = WICBitmapTransformFlipVertical; break;
        case 5: opt = static_cast<WICBitmapTransformOptions>(
                    WICBitmapTransformRotate270 | WICBitmapTransformFlipHorizontal); break;
        case 6: opt = WICBitmapTransformRotate90; break;
        case 7: opt = static_cast<WICBitmapTransformOptions>(
                    WICBitmapTransformRotate90 | WICBitmapTransformFlipHorizontal); break;
        case 8: opt = WICBitmapTransformRotate270; break;
        default: break;
      }
      if (opt != WICBitmapTransformRotate0) {
        ComPtr<IWICBitmapFlipRotator> rotator;
        if (SUCCEEDED(factory->CreateBitmapFlipRotator(&rotator)) &&
            SUCCEEDED(rotator->Initialize(frame.Get(), opt))) {
          oriented_src = rotator;
        }
      }
    }
    PropVariantClear(&prop);
  }

  // Preserve >8-bpc precision (e.g. 10-bit HIF / HEIC / AVIF) as 16-bit PNG when supported
  WICPixelFormatGUID target_fmt = GUID_WICPixelFormat24bppBGR;
  WICPixelFormatGUID src_fmt = {};
  if (SUCCEEDED(oriented_src->GetPixelFormat(&src_fmt))) {
    ComPtr<IWICComponentInfo> comp_info;
    ComPtr<IWICPixelFormatInfo> fmt_info;
    UINT bpp = 0, ch = 0;
    if (SUCCEEDED(factory->CreateComponentInfo(src_fmt, &comp_info)) &&
        SUCCEEDED(comp_info.As(&fmt_info)) &&
        SUCCEEDED(fmt_info->GetBitsPerPixel(&bpp)) &&
        SUCCEEDED(fmt_info->GetChannelCount(&ch)) &&
        ch > 0 && (bpp / ch) > 8) {
      target_fmt = GUID_WICPixelFormat48bppRGB;
    }
  }

  ComPtr<IWICFormatConverter> converter;
  hr = factory->CreateFormatConverter(&converter);
  if (FAILED(hr)) {
    if (err_out) *err_out = "Failed to create WIC format converter";
    cleanup();
    return false;
  }
  hr = converter->Initialize(oriented_src.Get(), target_fmt,
                             WICBitmapDitherTypeNone, nullptr, 0.0,
                             WICBitmapPaletteTypeCustom);
  if (FAILED(hr) && target_fmt == GUID_WICPixelFormat48bppRGB) {
    target_fmt = GUID_WICPixelFormat24bppBGR;
    hr = converter->Initialize(oriented_src.Get(), target_fmt,
                               WICBitmapDitherTypeNone, nullptr, 0.0,
                               WICBitmapPaletteTypeCustom);
  }
  if (FAILED(hr)) {
    if (err_out) *err_out = "Failed to convert HEIC/AVIF pixel format";
    cleanup();
    return false;
  }

  ComPtr<IWICStream> out_stream;
  hr = factory->CreateStream(&out_stream);
  if (FAILED(hr) || FAILED(out_stream->InitializeFromFilename(dest_w.c_str(), GENERIC_WRITE))) {
    if (err_out) *err_out = "Failed to create output PNG file";
    cleanup();
    return false;
  }

  ComPtr<IWICBitmapEncoder> encoder;
  hr = factory->CreateEncoder(GUID_ContainerFormatPng, nullptr, &encoder);
  if (FAILED(hr) || FAILED(encoder->Initialize(out_stream.Get(), WICBitmapEncoderNoCache))) {
    if (err_out) *err_out = "Failed to initialize WIC PNG encoder";
    cleanup();
    return false;
  }

  ComPtr<IWICBitmapFrameEncode> out_frame;
  hr = encoder->CreateNewFrame(&out_frame, nullptr);
  if (FAILED(hr) || FAILED(out_frame->Initialize(nullptr))) {
    if (err_out) *err_out = "Failed to create PNG output frame";
    cleanup();
    return false;
  }

  UINT w = 0, h = 0;
  converter->GetSize(&w, &h);
  out_frame->SetSize(w, h);
  WICPixelFormatGUID fmt = target_fmt;
  out_frame->SetPixelFormat(&fmt);

  // Best-effort copy of embedded ICC color context (e.g. Display P3 / Rec.2020) into the PNG
  UINT cc_count = 0;
  if (SUCCEEDED(frame->GetColorContexts(0, nullptr, &cc_count)) && cc_count > 0) {
    UINT capped = cc_count > 4 ? 4 : cc_count;
    std::vector<ComPtr<IWICColorContext>> cc_holders;
    std::vector<IWICColorContext*> cc_ptrs;
    cc_holders.reserve(capped);
    cc_ptrs.reserve(capped);
    for (UINT i = 0; i < capped; ++i) {
      ComPtr<IWICColorContext> ctx;
      if (SUCCEEDED(factory->CreateColorContext(&ctx))) {
        cc_ptrs.push_back(ctx.Get());
        cc_holders.push_back(std::move(ctx));
      }
    }
    UINT actual = 0;
    if (!cc_ptrs.empty() &&
        SUCCEEDED(frame->GetColorContexts(static_cast<UINT>(cc_ptrs.size()),
                                          cc_ptrs.data(), &actual)) &&
        actual > 0) {
      out_frame->SetColorContexts(actual, cc_ptrs.data());
    }
  }

  hr = out_frame->WriteSource(converter.Get(), nullptr);
  if (FAILED(hr) || FAILED(out_frame->Commit()) || FAILED(encoder->Commit())) {
    if (err_out) *err_out = "Failed to write PNG output frame";
    cleanup();
    return false;
  }

  cleanup();
  return true;
}


std::string WideToUtf8(const std::wstring& wide) {
  if (wide.empty()) return std::string();
  int len = WideCharToMultiByte(CP_UTF8, 0, wide.c_str(),
                                static_cast<int>(wide.size()), nullptr, 0,
                                nullptr, nullptr);
  if (len <= 0) return std::string();
  std::string out(static_cast<size_t>(len), '\0');
  WideCharToMultiByte(CP_UTF8, 0, wide.c_str(), static_cast<int>(wide.size()),
                      &out[0], len, nullptr, nullptr);
  return out;
}

std::wstring BuildClipboardPngPath(const std::wstring& dest_dir) {
  SYSTEMTIME st;
  GetLocalTime(&st);
  wchar_t fname[64];
  swprintf_s(fname, L"PM_CLIP_%04u%02u%02u_%02u%02u%02u_%03u.png",
             st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond,
             st.wMilliseconds);
  std::wstring full = dest_dir;
  if (!full.empty() && full.back() != L'\\' && full.back() != L'/') {
    full.push_back(L'\\');
  }
  full.append(fname);
  return full;
}

bool SaveHBitmapToPngWic(HBITMAP hbmp, const std::wstring& dest_w,
                         std::string* err_out) {
  using Microsoft::WRL::ComPtr;
  if (!hbmp) {
    if (err_out) *err_out = "Null HBITMAP";
    return false;
  }
  HRESULT hr_init = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  bool did_init = SUCCEEDED(hr_init);
  if (FAILED(hr_init) && hr_init != RPC_E_CHANGED_MODE) {
    if (err_out) *err_out = "COM initialization failed";
    return false;
  }
  auto cleanup = [&]() {
    if (did_init) CoUninitialize();
  };

  ComPtr<IWICImagingFactory> factory;
  HRESULT hr = CoCreateInstance(CLSID_WICImagingFactory, nullptr,
                                CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&factory));
  if (FAILED(hr)) {
    cleanup();
    if (err_out) *err_out = "WIC factory creation failed";
    return false;
  }
  ComPtr<IWICBitmap> wic_bmp;
  hr = factory->CreateBitmapFromHBITMAP(hbmp, nullptr,
                                        WICBitmapUsePremultipliedAlpha,
                                        &wic_bmp);
  if (FAILED(hr)) {
    hr = factory->CreateBitmapFromHBITMAP(hbmp, nullptr, WICBitmapIgnoreAlpha,
                                          &wic_bmp);
  }
  if (FAILED(hr)) {
    cleanup();
    if (err_out) *err_out = "WIC CreateBitmapFromHBITMAP failed";
    return false;
  }

  ComPtr<IWICStream> stream;
  hr = factory->CreateStream(&stream);
  if (SUCCEEDED(hr)) {
    hr = stream->InitializeFromFilename(dest_w.c_str(), GENERIC_WRITE);
  }
  ComPtr<IWICBitmapEncoder> encoder;
  if (SUCCEEDED(hr)) {
    hr = factory->CreateEncoder(GUID_ContainerFormatPng, nullptr, &encoder);
  }
  if (SUCCEEDED(hr)) {
    hr = encoder->Initialize(stream.Get(), WICBitmapEncoderNoCache);
  }
  ComPtr<IWICBitmapFrameEncode> frame_enc;
  if (SUCCEEDED(hr)) {
    hr = encoder->CreateNewFrame(&frame_enc, nullptr);
  }
  if (SUCCEEDED(hr)) {
    hr = frame_enc->Initialize(nullptr);
  }
  if (SUCCEEDED(hr)) {
    hr = frame_enc->WriteSource(wic_bmp.Get(), nullptr);
  }
  if (SUCCEEDED(hr)) {
    hr = frame_enc->Commit();
  }
  if (SUCCEEDED(hr)) {
    hr = encoder->Commit();
  }
  cleanup();
  if (FAILED(hr)) {
    if (err_out) *err_out = "WIC PNG encode failed";
    return false;
  }
  return true;
}

bool ReadClipboardImageOrFiles(HWND hwnd, const std::string& dest_dir_utf8,
                               std::string* kind_out,
                               std::vector<std::string>* paths_out,
                               std::string* err_out) {
  if (!OpenClipboard(hwnd)) {
    return false;
  }
  struct ClipboardGuard {
    ~ClipboardGuard() { CloseClipboard(); }
  } guard;

  // 1. Explorer-copied file paths (CF_HDROP) -> import directly without creating copies
  if (IsClipboardFormatAvailable(CF_HDROP)) {
    HANDLE hdrop_handle = GetClipboardData(CF_HDROP);
    if (hdrop_handle) {
      HDROP hdrop = static_cast<HDROP>(GlobalLock(hdrop_handle));
      if (hdrop) {
        UINT count = DragQueryFileW(hdrop, 0xFFFFFFFF, nullptr, 0);
        for (UINT i = 0; i < count; ++i) {
          UINT chars = DragQueryFileW(hdrop, i, nullptr, 0);
          if (chars > 0) {
            std::wstring wpath(chars + 1, L'\0');
            if (DragQueryFileW(hdrop, i, &wpath[0], chars + 1) > 0) {
              wpath.resize(chars);
              paths_out->push_back(WideToUtf8(wpath));
            }
          }
        }
        GlobalUnlock(hdrop_handle);
        if (!paths_out->empty()) {
          *kind_out = "files";
          return true;
        }
      }
    }
  }

  std::wstring dest_dir_w = Utf8ToWide(dest_dir_utf8);
  if (dest_dir_w.empty()) {
    return false;
  }
  CreateDirectoryW(dest_dir_w.c_str(), nullptr);

  // 2. Registered "PNG" clipboard format -> save lossless PNG bytes directly to PMCamera
  static UINT cf_png = RegisterClipboardFormatW(L"PNG");
  if (cf_png != 0 && IsClipboardFormatAvailable(cf_png)) {
    HANDLE hpng = GetClipboardData(cf_png);
    if (hpng) {
      SIZE_T sz = GlobalSize(hpng);
      const void* ptr = GlobalLock(hpng);
      if (ptr && sz > 16) {
        std::wstring dst_w = BuildClipboardPngPath(dest_dir_w);
        std::ofstream ofs(dst_w, std::ios::binary | std::ios::trunc);
        if (ofs.is_open()) {
          ofs.write(static_cast<const char*>(ptr), static_cast<std::streamsize>(sz));
          ofs.close();
          GlobalUnlock(hpng);
          *kind_out = "clipboard_copy";
          paths_out->push_back(WideToUtf8(dst_w));
          return true;
        }
      }
      if (ptr) GlobalUnlock(hpng);
    }
  }

  // 3. Pathless bitmap / screenshot (CF_BITMAP / CF_DIBV5 / CF_DIB) -> encode via WIC to PMCamera PNG
  if (IsClipboardFormatAvailable(CF_BITMAP)) {
    HBITMAP hbmp = static_cast<HBITMAP>(GetClipboardData(CF_BITMAP));
    if (hbmp) {
      std::wstring dst_w = BuildClipboardPngPath(dest_dir_w);
      if (SaveHBitmapToPngWic(hbmp, dst_w, err_out)) {
        *kind_out = "clipboard_copy";
        paths_out->push_back(WideToUtf8(dst_w));
        return true;
      }
    }
  }

  return false;
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());

  // Native Windows WIC HEIC/HEIF -> lossless PNG decoder channel
  storage_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(),
          "com.photonmeteor/storage",
          &flutter::StandardMethodCodec::GetInstance());
  storage_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
         std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result) {
        if (call.method_name() == "decodeHeicToPng") {
          const auto* args =
              std::get_if<flutter::EncodableMap>(call.arguments());
          if (!args) {
            result->Error("ARG_ERROR", "Expected map arguments");
            return;
          }
          auto src_it = args->find(flutter::EncodableValue("srcPath"));
          auto dst_it = args->find(flutter::EncodableValue("destPath"));
          if (src_it == args->end() || dst_it == args->end()) {
            result->Error("ARG_ERROR", "Missing srcPath or destPath");
            return;
          }
          const auto* src = std::get_if<std::string>(&src_it->second);
          const auto* dst = std::get_if<std::string>(&dst_it->second);
          if (!src || !dst) {
            result->Error("ARG_ERROR", "srcPath and destPath must be strings");
            return;
          }
          std::string err;
          if (DecodeHeicToPngWic(*src, *dst, &err)) {
            result->Success(flutter::EncodableValue(*dst));
          } else {
            result->Error("HEIC_DECODE_ERROR", err);
          }
          return;
        }
        if (call.method_name() == "readClipboardImage") {
          const auto* args =
              std::get_if<flutter::EncodableMap>(call.arguments());
          if (!args) {
            result->Error("ARG_ERROR", "Expected map arguments");
            return;
          }
          auto dir_it = args->find(flutter::EncodableValue("destDir"));
          if (dir_it == args->end()) {
            result->Error("ARG_ERROR", "Missing destDir");
            return;
          }
          const auto* dir_str = std::get_if<std::string>(&dir_it->second);
          if (!dir_str) {
            result->Error("ARG_ERROR", "destDir must be string");
            return;
          }
          std::string kind;
          std::vector<std::string> paths;
          std::string err;
          if (ReadClipboardImageOrFiles(GetHandle(), *dir_str, &kind, &paths, &err)) {
            flutter::EncodableList path_list;
            for (const auto& p : paths) {
              path_list.push_back(flutter::EncodableValue(p));
            }
            flutter::EncodableMap resp;
            resp[flutter::EncodableValue("kind")] = flutter::EncodableValue(kind);
            resp[flutter::EncodableValue("paths")] = flutter::EncodableValue(path_list);
            result->Success(flutter::EncodableValue(resp));
          } else {
            result->Success(flutter::EncodableValue());
          }
          return;
        }
        result->NotImplemented();
      });


  // Native Windows custom immersive titlebar & drag-and-drop control channel
  window_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(),
          "com.photonmeteor/window",
          &flutter::StandardMethodCodec::GetInstance());
  HWND host_hwnd = GetHandle();
  if (host_hwnd && IsWindow(host_hwnd)) {
    DragAcceptFiles(host_hwnd, TRUE);
    ChangeWindowMessageFilterEx(host_hwnd, WM_DROPFILES, MSGFLT_ALLOW, nullptr);
    ChangeWindowMessageFilterEx(host_hwnd, 0x0049 /* WM_COPYGLOBALDATA */, MSGFLT_ALLOW, nullptr);
  }
  window_channel_->SetMethodCallHandler(
      [host_hwnd](const flutter::MethodCall<flutter::EncodableValue>& call,
                  std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result) {
        if (!host_hwnd || !IsWindow(host_hwnd)) {
          result->Error("NO_WINDOW", "Host HWND unavailable");
          return;
        }
        const std::string& method = call.method_name();
        if (method == "startDrag") {
          ReleaseCapture();
          PostMessage(host_hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
          result->Success(flutter::EncodableValue(true));
          return;
        }
        if (method == "minimize") {
          ShowWindow(host_hwnd, SW_MINIMIZE);
          result->Success(flutter::EncodableValue(true));
          return;
        }
        if (method == "toggleMaximize") {
          const bool was_max = IsZoomed(host_hwnd) != FALSE;
          ShowWindow(host_hwnd, was_max ? SW_RESTORE : SW_MAXIMIZE);
          result->Success(flutter::EncodableValue(!was_max));
          return;
        }
        if (method == "isMaximized") {
          result->Success(flutter::EncodableValue(IsZoomed(host_hwnd) != FALSE));
          return;
        }
        if (method == "close") {
          PostMessage(host_hwnd, WM_CLOSE, 0, 0);
          result->Success(flutter::EncodableValue(true));
          return;
        }
        result->NotImplemented();
      });

  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([this]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  if (storage_channel_) {
    storage_channel_->SetMethodCallHandler(nullptr);
    storage_channel_.reset();
  }
  if (window_channel_) {
    window_channel_->SetMethodCallHandler(nullptr);
    window_channel_.reset();
  }
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

void FlutterWindow::OnChildContentRestored() {
  if (flutter_controller_) {
    flutter_controller_->ForceRedraw();
  }
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_FONTCHANGE:
      flutter_controller_->engine()->ReloadSystemFonts();
      break;
    case WM_DROPFILES: {
      HDROP hdrop = reinterpret_cast<HDROP>(wparam);
      if (hdrop) {
        flutter::EncodableList dropped_paths;
        UINT count = DragQueryFileW(hdrop, 0xFFFFFFFF, nullptr, 0);
        for (UINT i = 0; i < count; ++i) {
          UINT chars = DragQueryFileW(hdrop, i, nullptr, 0);
          if (chars > 0) {
            std::wstring wpath(chars + 1, L'\0');
            if (DragQueryFileW(hdrop, i, &wpath[0], chars + 1) > 0) {
              wpath.resize(chars);
              dropped_paths.push_back(flutter::EncodableValue(WideToUtf8(wpath)));
            }
          }
        }
        DragFinish(hdrop);
        if (!dropped_paths.empty() && window_channel_) {
          window_channel_->InvokeMethod(
              "onFilesDropped",
              std::make_unique<flutter::EncodableValue>(dropped_paths));
        }
      }
      return 0;
    }
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
