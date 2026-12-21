#include "flutter_window.h"

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>
#include <wincodec.h>
#include <wrl/client.h>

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
  static auto storage_channel =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(),
          "com.photonmeteor/storage",
          &flutter::StandardMethodCodec::GetInstance());
  storage_channel->SetMethodCallHandler(
      [](const flutter::MethodCall<flutter::EncodableValue>& call,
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
        result->NotImplemented();
      });


  // Native Windows custom immersive titlebar control channel
  static auto window_channel =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(),
          "com.photonmeteor/window",
          &flutter::StandardMethodCodec::GetInstance());
  HWND host_hwnd = GetHandle();
  window_channel->SetMethodCallHandler(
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

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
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
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
