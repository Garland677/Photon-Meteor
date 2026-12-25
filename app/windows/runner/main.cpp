#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>

#include "flutter_window.h"
#include "utils.h"

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command) {
  // Attach to console when present (e.g., 'flutter run') or create a
  // new console when running with a debugger.
  if (!::AttachConsole(ATTACH_PARENT_PROCESS) && ::IsDebuggerPresent()) {
    CreateAndAttachConsole();
  }

  // Initialize COM, so that it is available for use in the library and/or
  // plugins.
  // Synchronize with any immediately preceding instance still finishing DLL/GPU teardown
  // so reopening right after close never collides on GPU shader cache or settings/library files.
  HANDLE lifecycle_mutex = ::CreateMutexW(nullptr, FALSE, L"Local\\PhotonMeteor_LifecycleMutex");
  bool owns_lifecycle_mutex = false;
  if (lifecycle_mutex != nullptr) {
    DWORD wait_res = ::WaitForSingleObject(lifecycle_mutex, 4000);
    if (wait_res == WAIT_OBJECT_0 || wait_res == WAIT_ABANDONED) {
      owns_lifecycle_mutex = true;
    }
  }

  ::CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

  flutter::DartProject project(L"data");

  // Disable experimental Windows Impeller (OpenGLESSDF) backend which can
  // produce black-screen / white-box swapchain corruption on multi-GPU and
  // virtual display setups, and prefer the discrete high-performance GPU.
  project.set_impeller_switch(flutter::ImpellerSwitch::Disabled);
  project.set_gpu_preference(flutter::GpuPreference::HighPerformancePreference);

  std::vector<std::string> command_line_arguments =
      GetCommandLineArguments();

  project.set_dart_entrypoint_arguments(std::move(command_line_arguments));

  FlutterWindow window(project);
  Win32Window::Point origin(40, 40);
  Win32Window::Size size(1440, 900);
  if (!window.Create(L"Photon Meteor", origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessage(&msg, nullptr, 0, 0)) {
    ::TranslateMessage(&msg);
    ::DispatchMessage(&msg);
  }

  window.Destroy();
  ::CoUninitialize();

  if (lifecycle_mutex != nullptr) {
    if (owns_lifecycle_mutex) {
      ::ReleaseMutex(lifecycle_mutex);
    }
    ::CloseHandle(lifecycle_mutex);
  }

  // Terminate immediately after FlutterWindow and COM have cleanly shut down so background
  // native worker threadpools (Rayon/wgpu/ANGLE) cannot hang or crash in DllMain(DLL_PROCESS_DETACH)
  // and leave a zombie process behind when the user quickly reopens the app.
  ::TerminateProcess(::GetCurrentProcess(), EXIT_SUCCESS);
  return EXIT_SUCCESS;
}
