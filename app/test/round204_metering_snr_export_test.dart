import 'package:flutter_test/flutter_test.dart';
import 'package:photon_meteor/models/edit_document.dart';
import 'package:photon_meteor/pages/camera_page.dart';
import 'package:photon_meteor/services/app_settings_store.dart';
import 'package:photon_meteor/services/export_queue_service.dart';

void main() {
  group('Round 204 unified metering, full-image SNR auto-binning & adaptive export', () {
    test('Part 1: all camera captures use SceneAverage Restore metering and combine spot + EV onto Print exposure', () {
      for (final flash in [false, true]) {
        for (final spot in [false, true]) {
          expect(
            CameraPage.resolveCameraCaptureInputMeteringMode(
              capturedWithFlash: flash,
              pointMeteringActive: spot,
            ),
            InputMeteringMode.sceneAverage,
          );
        }
      }

      expect(
        CameraPage.computePostCaptureProjectionEv(
          baseProjectionEv: 0.0,
          spotMeterDeltaEv: 1.35,
          cameraEvOffset: 0.0,
        ),
        closeTo(1.35, 1e-6),
      );
      expect(
        CameraPage.computePostCaptureProjectionEv(
          baseProjectionEv: 0.0,
          spotMeterDeltaEv: 0.0,
          cameraEvOffset: -0.67,
        ),
        closeTo(-0.67, 1e-6),
      );
      expect(
        CameraPage.computePostCaptureProjectionEv(
          baseProjectionEv: 0.0,
          spotMeterDeltaEv: 1.5,
          cameraEvOffset: -0.5,
        ),
        closeTo(1.0, 1e-6),
      );
      expect(
        CameraPage.computePostCaptureProjectionEv(
          baseProjectionEv: 0.0,
          spotMeterDeltaEv: 4.0,
          cameraEvOffset: 2.5,
        ),
        5.0,
      );
      expect(
        CameraPage.computePostCaptureProjectionEv(
          baseProjectionEv: 0.0,
          spotMeterDeltaEv: -4.2,
          cameraEvOffset: -2.0,
        ),
        -5.0,
      );
    });

    test('Part 2: unified full-image SNR threshold triggers 1/4 binning regardless of resolution, respects toggle & manual override', () {
      final defaults = AppSettings.defaults();
      expect(defaults.cameraAutoBinLowSnr, isTrue);
      expect(AppSettings.fromJson(const {}).cameraAutoBinLowSnr, isTrue);
      expect(
        AppSettings.fromJson(defaults.copyWith(cameraAutoBinLowSnr: false).toJson()).cameraAutoBinLowSnr,
        isFalse,
      );

      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 6.8,
        ),
        PixelBinningMode.bin2x2,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 15.5,
        ),
        PixelBinningMode.original,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: false,
          snrDb: 12.0,
        ),
        PixelBinningMode.original,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.original,
          width: 4000,
          height: 3000,
          isRaw: true,
          autoBinLowSnr: true,
          snrDb: 6.5,
        ),
        PixelBinningMode.bin2x2,
      );
      expect(
        CameraPage.resolveCameraCaptureBinning(
          defaultBinning: DefaultBinningPreference.auto12Mp,
          width: 4000,
          height: 3000,
          isRaw: false,
          autoBinLowSnr: true,
          snrDb: 10.0,
        ),
        PixelBinningMode.original,
      );
    });

    test('Part 3: Android export runs full speed when idle in foreground and yields on active interaction or background', () {
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: true,
          running: true,
          activeInteraction: false,
        ),
        isFalse,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: true,
          running: true,
          activeInteraction: true,
        ),
        isTrue,
      );
      expect(
        ExportQueueService.shouldEnableUiYieldMode(
          isAndroid: true,
          appForeground: false,
          running: true,
          activeInteraction: false,
        ),
        isTrue,
      );
    });
  });
}
