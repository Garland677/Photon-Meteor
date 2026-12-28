package com.photonmeteor.photon_meteor

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.DngCreator
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.MeteringRectangle
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.DynamicRangeProfiles
import android.hardware.camera2.params.SessionConfiguration
import android.hardware.camera2.params.TonemapCurve
import android.location.Location
import android.location.LocationManager
import android.media.ExifInterface
import android.media.Image
import android.media.ImageReader
import android.net.Uri
import android.os.Build
import android.os.CancellationSignal
import android.os.Environment
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.provider.MediaStore
import android.util.Size
import android.view.Surface
import androidx.core.content.ContextCompat
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry
import java.io.File
import java.io.FileOutputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.abs
import kotlin.math.acos
import kotlin.math.atan2
import kotlin.math.exp
import kotlin.math.hypot
import kotlin.math.ln
import kotlin.math.log2
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import kotlin.math.sqrt

class PhotonCameraController(
    private val activity: Activity,
    private val textureRegistry: TextureRegistry,
    private val channel: MethodChannel,
) {
    data class LensCandidate(
        val id: String,
        val openCameraId: String,
        val supportsRaw: Boolean,
        val focal35mm: Double,
        val maxPixels: Long,
        val score: Int,
        val zoomRatioOverride: Float? = null,
        val physicalCameraId: String? = null,
        val wbGainR: Double = 1.0,
        val wbGainB: Double = 1.0,
        val facing: String = "back",
        val oisSupported: Boolean = true,
        val halMaxExpMs: Double = 0.0,
        val orientationFix: String = "auto",
    )

    data class LensInfo(
        val id: String,
        val label: String,
        val zoomRatio: Double,
        val supportsRaw: Boolean,
        val focal35mm: Double,
        val candidates: List<LensCandidate> = emptyList(),
        val facing: String = "back",
    )

    private enum class AfAeLockMode {
        AUTO,
        TAP_TEMPORARY,
        PERMANENT,
    }

    private data class SubPreviewFrame(
        val width: Int,
        val height: Int,
        val rgba: ByteArray,
        val previewAvgLinY: Double,
        val exposureNs: Long,
        val capturedMs: Long = System.currentTimeMillis(),
        val usedTonemapInverse: Boolean = false,
        val yuvLayoutInfo: String = "",
    )

    private val cameraManager: CameraManager =
        activity.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var subPreviewThread: HandlerThread? = null
    private var subPreviewHandler: Handler? = null
    private val ioExecutor = Executors.newFixedThreadPool(2) { r ->
        Thread({
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_BACKGROUND)
            } catch (_: Throwable) {}
            r.run()
        }, "PhotonCameraIO").apply { priority = Thread.MIN_PRIORITY + 1 }
    }

    private var textureEntry: TextureRegistry.SurfaceTextureEntry? = null
    private val openGeneration = AtomicLong(0L)
    private var previewSurface: Surface? = null
    @Volatile private var textureRecreateCount = 0
    @Volatile private var lastSurfaceHealthEvent: String? = null

    private fun isSurfaceLikelyBad(msg: String?): Boolean {
        if (msg.isNullOrBlank()) return false
        val low = msg.lowercase(Locale.US)
        return low.contains("abandoned") ||
            low.contains("bufferqueue") ||
            low.contains("surface") ||
            low.contains("released") ||
            low.contains("dead object") ||
            low.contains("configuration failed") ||
            low.contains("configure failed")
    }

    /** Must be called on UI thread. Reuses existing SurfaceTextureEntry unless null or released. */
    private fun ensureValidTextureEntryOnUi(): TextureRegistry.SurfaceTextureEntry {
        val existing = textureEntry
        if (existing != null) {
            val released = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                try { existing.surfaceTexture().isReleased } catch (_: Throwable) { true }
            } else {
                false
            }
            if (!released) return existing
            try { existing.release() } catch (_: Exception) {}
            textureEntry = null
            textureRecreateCount++
            lastSurfaceHealthEvent = "RELEASED_BEFORE_OPEN"
        }
        val created = textureRegistry.createSurfaceTexture()
        textureEntry = created
        return created
    }

    /** Releases the current SurfaceTextureEntry and creates a fresh one on the UI thread. */
    private fun recreateTextureEntryOnUiSync(reason: String): TextureRegistry.SurfaceTextureEntry {
        var created: TextureRegistry.SurfaceTextureEntry? = null
        val doRecreate = {
            val old = textureEntry
            textureEntry = null
            try { previewSurface?.release() } catch (_: Exception) {}
            previewSurface = null
            if (old != null) {
                try { old.release() } catch (_: Exception) {}
            }
            val fresh = textureRegistry.createSurfaceTexture()
            textureEntry = fresh
            textureRecreateCount++
            lastSurfaceHealthEvent = "RECREATED($reason -> tex=${fresh.id()})"
            created = fresh
        }
        if (android.os.Looper.myLooper() == android.os.Looper.getMainLooper()) {
            doRecreate()
        } else {
            val latch = java.util.concurrent.CountDownLatch(1)
            activity.runOnUiThread {
                try {
                    doRecreate()
                } finally {
                    latch.countDown()
                }
            }
            try { latch.await(1000L, java.util.concurrent.TimeUnit.MILLISECONDS) } catch (_: InterruptedException) {}
        }
        return created ?: textureEntry ?: throw IllegalStateException("Failed to recreate SurfaceTextureEntry")
    }
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var stillReader: ImageReader? = null
    private val stillReaderLock = Object()
    private val stillReaderInFlightCount = java.util.IdentityHashMap<ImageReader, Int>()
    private val stillReaderPendingClose =
        java.util.Collections.newSetFromMap(java.util.IdentityHashMap<ImageReader, Boolean>())

    private fun retainStillReaderForImage(reader: ImageReader?) {
        if (reader == null) return
        synchronized(stillReaderLock) {
            stillReaderInFlightCount[reader] = (stillReaderInFlightCount[reader] ?: 0) + 1
        }
    }

    private fun releaseStillReaderForImage(reader: ImageReader?) {
        if (reader == null) return
        var shouldClose = false
        synchronized(stillReaderLock) {
            val next = (stillReaderInFlightCount[reader] ?: 0) - 1
            if (next <= 0) {
                stillReaderInFlightCount.remove(reader)
                if (stillReaderPendingClose.remove(reader)) {
                    shouldClose = true
                }
            } else {
                stillReaderInFlightCount[reader] = next
            }
        }
        if (shouldClose) {
            try { reader.close() } catch (_: Exception) {}
        }
    }

    private fun closeStillReaderSafely(reader: ImageReader?) {
        if (reader == null) return
        try { reader.setOnImageAvailableListener(null, null) } catch (_: Exception) {}
        var closeNow = false
        synchronized(stillReaderLock) {
            val inflight = stillReaderInFlightCount[reader] ?: 0
            if (inflight > 0) {
                stillReaderPendingClose.add(reader)
            } else {
                stillReaderPendingClose.remove(reader)
                closeNow = true
            }
        }
        if (closeNow) {
            try { reader.close() } catch (_: Exception) {}
        }
    }
    private var subPreviewReader: ImageReader? = null

    private var activeLensId: String? = null
    private var activeOpenCameraId: String? = null
    private var activeChars: CameraCharacteristics? = null
    private var activeStillChars: CameraCharacteristics? = null
    private var activePhysicalCameraId: String? = null
    private var activeSupportsRaw: Boolean = false
    private var activeZoomRatio: Float? = null
    @Volatile private var activeWbGainR: Double = 1.0
    @Volatile private var activeWbGainB: Double = 1.0
    @Volatile private var activeOisSupported: Boolean = true
    @Volatile private var activeHalMaxExpMs: Double = 0.0
    @Volatile private var activeFocal35mm: Double = 24.0
    @Volatile private var activeOrientationFix: String = "auto"
    private var sensorOrientation: Int = 90
    @Volatile private var activeLensFacing: Int = CameraCharacteristics.LENS_FACING_BACK
    @Volatile private var deviceRotationDeg: Int = 0
    private val sensorManager: SensorManager? =
        activity.getSystemService(Context.SENSOR_SERVICE) as? SensorManager
    private var orientationSensorListener: SensorEventListener? = null
    @Volatile private var orientationSensorTypeName: String = "NONE"
    @Volatile private var orientationInitialized: Boolean = false
    @Volatile private var lastGravityX: Float = 0f
    @Volatile private var lastGravityY: Float = 0f
    @Volatile private var lastGravityZ: Float = 0f
    @Volatile private var lastGravityEmitMs: Long = 0L
    @Volatile private var previewFirstFrameEmittedGen: Long = -1L
    @Volatile private var lastRawOrientationDeg: Int = -1
    private val accelLowPass = FloatArray(3)
    private var accelLowPassReady: Boolean = false
    // IMU motion-based unlock for single-tap temporary AF/AE lock (turn / shake only; PERMANENT lock ignores IMU)
    private var tapMotionSensorListener: SensorEventListener? = null
    @Volatile private var tapMotionHasRotationSensor: Boolean = false
    @Volatile private var tapMotionHasLinearSensor: Boolean = false
    @Volatile private var tapMotionBaselineReady: Boolean = false
    @Volatile private var tapMotionArmedMs: Long = 0L
    @Volatile private var tapMotionShakeAccumMs: Long = 0L
    @Volatile private var tapMotionLastLinearMs: Long = 0L
    @Volatile private var tapMotionLastGyroNs: Long = 0L
    @Volatile private var tapMotionGyroAccumRad: Double = 0.0
    private val tapBaseQuat = FloatArray(4)
    private val tapAccelGravity = FloatArray(3)
    private var tapAccelGravityReady: Boolean = false
    private val tapMotionUnlockedDispatched = AtomicBoolean(false)
    private var previewSize: Size = Size(1440, 1080)
    private var availableLenses: List<LensInfo> = emptyList()

    // Exposure & AF/AE state
    private var evSteps: Int = 0
    // Adaptive Auto-AE zero-point compensation for OEM HALs that intentionally underexpose
    // RAW by 1.0-1.5 EV assuming their own DRC/LTM tonemap will lift midtones.
    @Volatile private var autoMeterBiasSteps: Int = 0
    // Auto dark slow-shutter assist: aggressively extends Auto shutter up to 1/10s (100ms)
    // whenever Auto equivalent ISO exceeds 400 so dark scenes trade high ISO noise for 1/10s
    // shutter with smooth closed-loop exposure tracking and hysteresis exit.
    @Volatile private var autoDarkSlowShutterActive: Boolean = false
    @Volatile private var autoDarkShutterNs: Long = 0L
    @Volatile private var autoDarkIso: Int = 0
    @Volatile private var autoDarkBoost: Int = 100
    @Volatile private var autoDarkLowCount: Int = 0
    @Volatile private var lastAutoDarkAdjustMs: Long = 0L
    @Volatile private var autoDarkLastDir: Int = 0
    @Volatile private var autoDarkLastDirMs: Long = 0L
    @Volatile private var autoDarkHoldUntilMs: Long = 0L
    @Volatile private var autoDarkHoldRefY: Double = 0.0
    @Volatile private var autoDarkExitMs: Long = 0L
    @Volatile private var autoDarkOverbrightCount: Int = 0
    @Volatile private var autoDarkUse100msCap: Boolean = false

    private fun clearAutoDarkSlowShutter(recordExitCooldown: Boolean = false) {
        autoDarkSlowShutterActive = false
        autoDarkShutterNs = 0L
        autoDarkIso = 0
        autoDarkBoost = 100
        autoDarkLowCount = 0
        lastAutoDarkAdjustMs = 0L
        autoDarkLastDir = 0
        autoDarkLastDirMs = 0L
        autoDarkHoldUntilMs = 0L
        autoDarkHoldRefY = 0.0
        autoDarkOverbrightCount = 0
        autoDarkUse100msCap = false
        if (recordExitCooldown) {
            autoDarkExitMs = System.currentTimeMillis()
        }
    }
    @Volatile private var lastAutoMeterAdjustMs: Long = 0L
    private var manualShutterNs: Long? = null // null => Auto shutter
    private var manualIso: Int? = null        // null => Auto ISO (total equivalent ISO)
    @Volatile private var autoCompensatedTotalIso: Double = 200.0
    @Volatile private var autoCompensatedShutterNs: Double = 10_000_000.0
    @Volatile private var manualAnchorProduct: Double = 2_000_000_000.0
    @Volatile private var manualAnchorEvSteps: Int = 0
    @Volatile private var lastAeExposureNs: Long = 10_000_000L // 1/100s fallback
    @Volatile private var lastPreviewNeutral: DoubleArray? = null
    @Volatile private var lastPreviewAwbGains: DoubleArray? = null
    @Volatile private var lastAeIso: Int = 200
    @Volatile private var lastAePostRawBoost: Int = 100
    @Volatile private var lastAeHasTelemetry: Boolean = false
    @Volatile private var cachedLocation: Location? = null
    @Volatile private var locationCancelSignal: CancellationSignal? = null
    @Volatile private var lastTelemetryPushMs: Long = 0L
    @Volatile private var lastPushedExposureNs: Long = 0L
    @Volatile private var lastPushedIso: Int = 0
    @Volatile private var lastPreviewAvgLinY: Double = 0.184
    private val srgbToLinLut: DoubleArray = DoubleArray(256) { i ->
        val s = i / 255.0
        if (s <= 0.04045) s / 12.92 else ((s + 0.055) / 1.055).pow(2.4)
    }
    // Fallback inverse-ISP LUT used ONLY when HAL does not report TONEMAP_CURVE
    private val fallbackInvIspLinLut: DoubleArray = DoubleArray(256) { i ->
        val lin = srgbToLinLut[i]
        if (lin <= 1e-6) 0.0 else (0.16 * (lin / 0.16).pow(0.78)).coerceIn(0.0, 1.0)
    }
    // Fixed deterministic sRGB OETF curve to disable HAL dynamic LTM/shadow-boost in Auto preview
    private val standardSrgbTonemapCurve: TonemapCurve by lazy {
        val pts = FloatArray(34)
        for (i in 0 until 17) {
            val x = i / 16.0f
            val y = if (x <= 0.0031308f) {
                (12.92f * x).coerceIn(0.0f, 1.0f)
            } else {
                (1.055f * x.toDouble().pow(1.0 / 2.4).toFloat() - 0.055f).coerceIn(0.0f, 1.0f)
            }
            pts[i * 2] = x
            pts[i * 2 + 1] = y
        }
        TonemapCurve(pts, pts, pts)
    }
    private val fallbackInvIspRemapU8: ByteArray = ByteArray(256) { i ->
        val lin = fallbackInvIspLinLut[i]
        val srgb = if (lin <= 0.0031308) 12.92 * lin else 1.055 * lin.pow(1.0 / 2.4) - 0.055
        (srgb.coerceIn(0.0, 1.0) * 255.0).roundToInt().coerceIn(0, 255).toByte()
    }
    @Volatile private var lockMode: AfAeLockMode = AfAeLockMode.AUTO
    private var afRegion: MeteringRectangle? = null
    private var aeRegions: Array<MeteringRectangle>? = null

    private enum class FlashPrepState(val wire: String) {
        OFF("off"),
        PREPARING("preparing"),
        READY("ready"),
    }

    private enum class FlashSource(val wire: String) {
        NONE("none"),
        NATIVE("native"),
        AUX_TORCH("aux_torch"),
        SCREEN("screen"),
    }

    @Volatile private var auxFlashCameraId: String? = null
    @Volatile private var auxTorchActive: Boolean = false
    @Volatile private var auxTorchReportedOn: Boolean = false
    @Volatile private var auxTorchUnavailable: Boolean = false
    private val auxFlashBlockedLensIds = java.util.Collections.synchronizedSet(mutableSetOf<String>())
    private var torchCallbackRegistered: Boolean = false
    private val torchCallback = object : CameraManager.TorchCallback() {
        override fun onTorchModeUnavailable(cameraId: String) {
            if (cameraId == auxFlashCameraId) {
                auxTorchUnavailable = true
                auxTorchReportedOn = false
            }
        }

        override fun onTorchModeChanged(cameraId: String, enabled: Boolean) {
            if (cameraId == auxFlashCameraId) {
                auxTorchUnavailable = false
                auxTorchReportedOn = enabled
                if (enabled &&
                    !flashTorchActive &&
                    !flashCaptureActive &&
                    !auxTorchActive &&
                    flashPrepState != FlashPrepState.PREPARING &&
                    flashTorchForceOffRetries < 3
                ) {
                    flashTorchForceOffRetries += 1
                    cameraHandler?.post {
                        if (!flashTorchActive && !flashCaptureActive && flashPrepState != FlashPrepState.PREPARING) {
                            setAuxTorchLocked(false, force = true)
                        }
                    }
                }
            }
        }
    }

    private fun ensureAuxFlashDiscoveryAndCallbackLocked() {
        if (auxFlashCameraId == null) {
            var found: String? = null
            try {
                val ids = cameraManager.cameraIdList
                // Prefer rear main camera "0" when it owns the physical flash unit
                if (ids.contains("0")) {
                    val c0 = cameraManager.getCameraCharacteristics("0")
                    if (c0.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK &&
                        c0.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
                    ) {
                        found = "0"
                    }
                }
                if (found == null) {
                    for (id in ids) {
                        val c = try { cameraManager.getCameraCharacteristics(id) } catch (_: Exception) { continue }
                        if (c.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK &&
                            c.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
                        ) {
                            found = id
                            break
                        }
                    }
                }
            } catch (_: Exception) {}
            auxFlashCameraId = found
        }
        val handler = cameraHandler
        if (!torchCallbackRegistered && handler != null && auxFlashCameraId != null) {
            try {
                cameraManager.registerTorchCallback(torchCallback, handler)
                torchCallbackRegistered = true
            } catch (_: Exception) {}
        }
    }

    private fun resolveFlashSource(
        chars: CameraCharacteristics? = activeChars,
        openCamId: String? = activeOpenCameraId,
        lensId: String? = activeLensId,
        facing: Int = activeLensFacing,
    ): FlashSource {
        if (facing == CameraCharacteristics.LENS_FACING_FRONT) return FlashSource.SCREEN
        if (chars?.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true) {
            return FlashSource.NATIVE
        }
        val auxId = auxFlashCameraId
        if (auxId != null &&
            auxId != openCamId &&
            !auxTorchUnavailable &&
            (lensId == null || !auxFlashBlockedLensIds.contains(lensId))
        ) {
            return FlashSource.AUX_TORCH
        }
        return FlashSource.NONE
    }

    private fun setAuxTorchLocked(enabled: Boolean, force: Boolean = false): Boolean {
        val auxId = auxFlashCameraId ?: return false
        if (!enabled && !force && !auxTorchActive && !auxTorchReportedOn) {
            return true
        }
        return try {
            cameraManager.setTorchMode(auxId, enabled)
            auxTorchActive = enabled
            if (!enabled) {
                auxTorchReportedOn = false
            }
            true
        } catch (e: Exception) {
            android.util.Log.w("PhotonFlash", "setTorchMode($auxId, $enabled) failed: ${e.message}")
            if (enabled) {
                auxTorchActive = false
                activeLensId?.let { auxFlashBlockedLensIds.add(it) }
            } else {
                auxTorchActive = false
                auxTorchReportedOn = false
            }
            false
        }
    }

    @Volatile private var flashPrepState: FlashPrepState = FlashPrepState.OFF
    @Volatile private var flashTorchActive: Boolean = false
    @Volatile private var flashCaptureActive: Boolean = false
    @Volatile private var flashMeasuredExposureNs: Long = 0L
    @Volatile private var flashMeasuredIso: Int = 0
    @Volatile private var flashMeasuredPostRawBoost: Int = 100
    @Volatile private var flashMeasuredNeutral: DoubleArray? = null
    @Volatile private var flashMeasuredAwbGains: DoubleArray? = null
    @Volatile private var flashMeasuredNeutralIsPhysical: Boolean = false
    @Volatile private var flashCaptureNeutral: DoubleArray? = null
    @Volatile private var flashCaptureAwbGains: DoubleArray? = null
    @Volatile private var flashCaptureNeutralIsPhysical: Boolean = false
    @Volatile private var flashCapturePrevNeutral: DoubleArray? = null
    @Volatile private var flashCaptureAwbStableFrames: Int = 0
    @Volatile private var flashWarmupAwbExtraFrames: Int = 0
    @Volatile private var flashPrepStartedMs: Long = 0L
    @Volatile private var flashPrepStableFrames: Int = 0
    @Volatile private var flashPrepPrevExpNs: Long = 0L
    @Volatile private var flashPrepPrevIso: Int = 0
    @Volatile private var flashPrepPrevNeutral: DoubleArray? = null
    @Volatile private var flashPrepAwbStableFrames: Int = 0
    @Volatile private var flashPrepWaitAf: Boolean = true
    @Volatile private var flashPrepAfTriggered: Boolean = false
    @Volatile private var flashPrepAfTriggerMs: Long = 0L
    @Volatile private var flashPrepSawActiveScan: Boolean = false
    @Volatile private var flashPrepLitFrames: Int = 0
    @Volatile private var flashPrepAfRetries: Int = 0
    private var flashPrepAfStartRunnable: Runnable? = null
    private var flashPrepTimeoutRunnable: Runnable? = null
    @Volatile private var flashWarmupSkipLitFrames: Int = 0
    @Volatile private var flashWarmupWaitFrames: Int = 0
    @Volatile private var flashCaptureMinSensorTs: Long = 0L
    @Volatile private var flashCaptureSeq: Long = 0L
    @Volatile private var activeFlashCaptureTag: String? = null
    @Volatile private var flashCaptureStartedMs: Long = 0L
    private var flashWarmupCallback: (() -> Unit)? = null
    private var flashWarmupTimeoutRunnable: Runnable? = null
    @Volatile private var flashResidualTorchFrames: Int = 0
    @Volatile private var flashTorchForceOffRetries: Int = 0

    private fun isFlashLitResult(request: CaptureRequest, result: TotalCaptureResult): Boolean {
        val expectedTag = activeFlashCaptureTag
        if (expectedTag != null) {
            return request.tag == expectedTag
        }
        if (resolveFlashSource(activeChars, activeOpenCameraId, activeLensId, activeLensFacing) == FlashSource.SCREEN &&
            (flashCaptureActive || flashTorchActive)
        ) {
            return true
        }
        if (auxTorchActive) return true
        val reqFlash = request.get(CaptureRequest.FLASH_MODE)
        val resFlash = result.get(CaptureResult.FLASH_MODE)
        return reqFlash == CameraMetadata.FLASH_MODE_TORCH ||
            resFlash == CameraMetadata.FLASH_MODE_TORCH
    }

    private fun submitExplicitFlashOffFrame(stopRepeatingFirst: Boolean = false) {
        val device = cameraDevice ?: return
        val session = captureSession ?: return
        val pSurf = previewSurface ?: return
        val hasFlashHw = activeChars?.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
        if (!hasFlashHw) return
        try {
            if (stopRepeatingFirst) {
                try { session.stopRepeating() } catch (_: Exception) {}
            }
            val offReq = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
            offReq.addTarget(pSurf)
            applyExposureAndAfToBuilder(offReq)
            offReq.set(CaptureRequest.FLASH_MODE, CameraMetadata.FLASH_MODE_OFF)
            session.capture(offReq.build(), previewCaptureCallback, cameraHandler)
        } catch (_: Exception) {}
    }

    private fun forceTurnOffFlashTorchLocked(stopRepeatingFirst: Boolean = false) {
        val wasNativeActive = flashCaptureActive || flashTorchActive
        val wasAuxActive = auxTorchActive || auxTorchReportedOn
        flashWarmupTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashWarmupTimeoutRunnable = null
        flashWarmupCallback = null
        flashCaptureActive = false
        flashTorchActive = false
        if (wasAuxActive || stopRepeatingFirst) {
            setAuxTorchLocked(false, force = wasAuxActive || stopRepeatingFirst)
        }
        flashWarmupSkipLitFrames = 0
        flashWarmupWaitFrames = 0
        flashCaptureMinSensorTs = 0L
        activeFlashCaptureTag = null
        flashResidualTorchFrames = 0
        if (flashPrepState == FlashPrepState.READY) {
            clearLockedAeSnapshot()
        }
        if (wasNativeActive || stopRepeatingFirst) {
            submitExplicitFlashOffFrame(stopRepeatingFirst = stopRepeatingFirst)
        }
        updateRepeatingPreview(triggerAf = false)
    }

    private fun restorePreviewAfterCapture() {
        val wasFlash = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn ||
            flashPrepState != FlashPrepState.OFF
        flashTorchForceOffRetries = 0
        forceTurnOffFlashTorchLocked(stopRepeatingFirst = wasFlash)
    }

    private fun notifyFlashState(state: FlashPrepState) {
        activity.runOnUiThread {
            try {
                channel.invokeMethod("onFlashStateChanged", mapOf("state" to state.wire))
            } catch (_: Exception) {}
        }
    }

    private fun resetFlashStateLocked(notify: Boolean = true) {
        flashPrepAfStartRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashPrepAfStartRunnable = null
        flashPrepTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashPrepTimeoutRunnable = null
        flashPrepAfTriggered = false
        flashPrepAfTriggerMs = 0L
        flashPrepSawActiveScan = false
        flashPrepLitFrames = 0
        flashPrepAfRetries = 0
        flashWarmupTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashWarmupTimeoutRunnable = null
        flashWarmupSkipLitFrames = 0
        flashWarmupWaitFrames = 0
        flashCaptureMinSensorTs = 0L
        activeFlashCaptureTag = null
        flashWarmupCallback = null
        val changed = flashPrepState != FlashPrepState.OFF || flashTorchActive || flashCaptureActive
        flashPrepState = FlashPrepState.OFF
        flashTorchActive = false
        flashCaptureActive = false
        if (auxTorchActive || auxTorchReportedOn) {
            setAuxTorchLocked(false)
        }
        flashMeasuredExposureNs = 0L
        flashMeasuredIso = 0
        flashMeasuredPostRawBoost = 100
        flashMeasuredNeutral = null
        flashMeasuredAwbGains = null
        flashMeasuredNeutralIsPhysical = false
        flashCaptureNeutral = null
        flashCaptureAwbGains = null
        flashCaptureNeutralIsPhysical = false
        flashCapturePrevNeutral = null
        flashCaptureAwbStableFrames = 0
        flashWarmupAwbExtraFrames = 0
        flashPrepStableFrames = 0
        flashPrepPrevExpNs = 0L
        flashPrepPrevIso = 0
        flashPrepPrevNeutral = null
        flashPrepAwbStableFrames = 0
        if (notify && changed) {
            notifyFlashState(FlashPrepState.OFF)
        }
    }

    private fun completeFlashPrepareLocked(
        expNs: Long?,
        iso: Int?,
        postRawBoost: Int?,
        measuredNeutral: DoubleArray? = null,
        measuredAwbGains: DoubleArray? = null,
    ) {
        if (flashPrepState != FlashPrepState.PREPARING) return
        flashPrepAfStartRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashPrepAfStartRunnable = null
        flashPrepTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        flashPrepTimeoutRunnable = null
        val hadSawActiveScan = flashPrepSawActiveScan
        val afRetriesUsed = flashPrepAfRetries
        val afElapsedMs = if (flashPrepAfTriggered && flashPrepAfTriggerMs > 0L) {
            (System.currentTimeMillis() - flashPrepAfTriggerMs).coerceAtLeast(0L)
        } else 0L
        val lastAfState = lastPreviewCaptureResult?.get(CaptureResult.CONTROL_AF_STATE)
        flashPrepAfTriggered = false
        flashPrepAfTriggerMs = 0L
        flashPrepSawActiveScan = false
        flashPrepLitFrames = 0
        flashPrepAfRetries = 0
        val useSpotFlash = spotAeForFlash && spotAeCmdExpNs > 0L && spotAeCmdIso > 0
        val effExp = if (useSpotFlash) {
            (spotAeActualExpNs.takeIf { it > 0L } ?: spotAeCmdExpNs).coerceAtLeast(1_000_000L)
        } else {
            (expNs?.takeIf { it > 0L } ?: lastAeExposureNs).coerceAtLeast(1_000_000L)
        }
        val effIso = if (useSpotFlash) {
            (spotAeActualIso.takeIf { it > 0 } ?: spotAeCmdIso).coerceAtLeast(50)
        } else {
            (iso?.takeIf { it > 0 } ?: lastAeIso).coerceAtLeast(50)
        }
        val effBoost = if (useSpotFlash) {
            spotAeActualBoost.coerceIn(100, 1600)
        } else {
            (postRawBoost ?: lastAePostRawBoost).coerceIn(100, 1600)
        }
        cancelSpotAeConvergence()
        flashMeasuredExposureNs = effExp
        flashMeasuredIso = effIso
        flashMeasuredPostRawBoost = effBoost
        val resolvedNeutral = measuredNeutral?.takeIf { !isDegenerateUnitRgb(it) }
            ?: lastPreviewNeutral?.takeIf { !isDegenerateUnitRgb(it) }
        val resolvedGains = measuredAwbGains?.takeIf { !isDegenerateUnitRgb(it) }
            ?: lastPreviewAwbGains?.takeIf { !isDegenerateUnitRgb(it) }
        flashMeasuredNeutral = resolvedNeutral?.clone()
        flashMeasuredAwbGains = resolvedGains?.clone()
        flashMeasuredNeutralIsPhysical = lastPreviewNeutralIsPhysical
        android.util.Log.i(
            "PhotonFlash",
            "Flash prepare complete: exp=${effExp / 1_000_000.0}ms iso=$effIso boost=$effBoost " +
                "afState=$lastAfState sawActiveScan=$hadSawActiveScan afRetries=$afRetriesUsed afElapsedMs=$afElapsedMs " +
                "neutral=${flashMeasuredNeutral?.joinToString(",") { String.format(Locale.US, "%.4f", it) } ?: "null"}",
        )
        flashTorchActive = false
        val hadAux = auxTorchActive || auxTorchReportedOn
        if (hadAux) {
            setAuxTorchLocked(false, force = true)
        }
        flashResidualTorchFrames = 0
        flashTorchForceOffRetries = 0
        submitExplicitFlashOffFrame(stopRepeatingFirst = true)
        flashPrepState = FlashPrepState.READY
        // Hold AF locked at flash-measured focus position while torch is off in standby.
        lockMode = AfAeLockMode.PERMANENT
        clearLockedAeSnapshot()
        updateRepeatingPreview(triggerAf = false)
        notifyFlashState(FlashPrepState.READY)
    }
    @Volatile private var tapLockTimestampMs: Long = 0L
    @Volatile private var lockedLumaGrid: FloatArray? = null
    @Volatile private var tapLockChangeStreak: Int = 0
    @Volatile private var lockedAeHoldActive: Boolean = false
    @Volatile private var lockedAeUseManualHold: Boolean = false
    @Volatile private var lockedAeExposureNs: Long = 0L
    @Volatile private var lockedAeIso: Int = 0
    @Volatile private var lockedAePostRawBoost: Int = 100
    @Volatile private var lockedAeEvSteps: Int = 0
    private var splitAeRelockRunnable: Runnable? = null
    @Volatile private var remeterPending: Boolean = false
    @Volatile private var remeterPermanent: Boolean = false
    @Volatile private var remeterStartMs: Long = 0L
    @Volatile private var remeterStableFrames: Int = 0
    @Volatile private var remeterLastExpNs: Long = 0L
    @Volatile private var remeterLastIso: Int = 0
    // Clean Auto-AE baseline (never polluted by AE_MODE_OFF spot-AE or manual locks)
    @Volatile private var lastAutoAeExposureNs: Long = 0L
    @Volatile private var lastAutoAeIso: Int = 0
    @Volatile private var lastAutoAePostRawBoost: Int = 100
    @Volatile private var lastAutoAeHasTelemetry: Boolean = false

    private data class PreviewExposureRecord(
        val sensorTs: Long,
        val expNs: Long,
        val iso: Int,
        val boost: Int,
        val tag: String?,
    )
    private val previewExpRing = Array<PreviewExposureRecord?>(24) { null }
    private var previewExpRingIdx: Int = 0

    // Pipeline-synchronized iterative closed-loop software Spot-AE state (mutated on cameraHandler)
    @Volatile private var spotAeConverging: Boolean = false
    @Volatile private var spotAeManualOverrideActive: Boolean = false
    @Volatile private var spotAePermanent: Boolean = false
    @Volatile private var spotAeContinuousDrag: Boolean = false
    @Volatile private var spotAeForFlash: Boolean = false
    @Volatile private var spotAeFlashPendingStart: Boolean = false
    @Volatile private var spotAeTargetX: Double = 0.5
    @Volatile private var spotAeTargetY: Double = 0.5
    @Volatile private var spotAeCmdExpNs: Long = 0L
    @Volatile private var spotAeCmdIso: Int = 0
    @Volatile private var spotAeCmdBoost: Int = 100
    @Volatile private var spotAeActualExpNs: Long = 0L
    @Volatile private var spotAeActualIso: Int = 0
    @Volatile private var spotAeActualBoost: Int = 100
    @Volatile private var spotAeHalPreviewMaxExpNs: Long = Long.MAX_VALUE
    @Volatile private var spotAeSessionSeq: Long = 0L
    @Volatile private var spotAeExpectedTag: String? = null
    @Volatile private var spotAeTagMatchedFrames: Int = 0
    @Volatile private var spotAeTagLastExpNs: Long = 0L
    @Volatile private var spotAeTagLastIso: Int = 0
    @Volatile private var spotAeWaitingApply: Boolean = false
    @Volatile private var spotAeApplySubmittedMs: Long = 0L
    @Volatile private var spotAeConfirmedTs: Long = 0L
    @Volatile private var spotAeSteps: Int = 0
    @Volatile private var spotAeStartMs: Long = 0L
    private var spotAeTimeoutRunnable: Runnable? = null

    // Sub-preview state (5-15 fps)
    private val latestSubFrame = AtomicReference<SubPreviewFrame?>(null)
    private val lastPreviewSnapshot = AtomicReference<SubPreviewFrame?>(null)
    @Volatile private var lastSubFrameMs: Long = 0L
    @Volatile private var subPreviewIntervalMs: Long = 65L
    @Volatile private var subPreviewTargetShortSide: Int = 180
    @Volatile private var lastPreviewCaptureResult: TotalCaptureResult? = null
    @Volatile private var lastPreviewTonemapRemapU8: ByteArray? = null
    @Volatile private var lastPreviewTonemapLinLut: DoubleArray? = null
    @Volatile private var lastPreviewTonemapPoints: Int = 0
    @Volatile private var lastPreviewNeutralIsPhysical: Boolean = false
    @Volatile private var lastPreviewDynBl: Double? = null
    @Volatile private var cameraSessionOpenedMs: Long = 0L
    @Volatile private var subPreviewDisabledByFallback: Boolean = false
    @Volatile private var previewBoundToPhysical: Boolean = false
    @Volatile private var customLensOverrides: List<LensInfo>? = null
    private val capturingNow = AtomicBoolean(false)
    @Volatile private var captureStartedMs: Long = 0L
    @Volatile private var pendingManualShutterNs: Long? = null
    @Volatile private var hasPendingManualShutter: Boolean = false

    private fun clearLockedAeSnapshot() {
        lockedAeHoldActive = false
        lockedAeUseManualHold = false
        lockedAeExposureNs = 0L
        lockedAeIso = 0
        lockedAePostRawBoost = 100
        lockedAeEvSteps = 0
    }

    private fun latchLockedAeSnapshot(
        expNs: Long = lastAeExposureNs,
        iso: Int = lastAeIso,
        postRawBoost: Int = lastAePostRawBoost,
        useManualHold: Boolean = false,
    ) {
        if (manualShutterNs != null || manualIso != null) {
            clearLockedAeSnapshot()
            return
        }
        if (expNs <= 0L || iso <= 0) return
        val sensorChars = activeStillChars ?: activeChars
        val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
        val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            sensorChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                ?: activeChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
        } else null
        val clampedExp = expNs.coerceIn(effExpMinNs, effExpMaxNs)
        val safeBoost = postRawBoost.coerceIn(100, 1600)
        val effIsoRaw = (iso.toDouble() * (safeBoost / 100.0)).roundToInt().coerceAtLeast(1)
        val maxBoostAvail = boostRange?.upper ?: 100
        val isoClampedUnrecoverable =
            (isoRange != null && effIsoRaw > (isoRange.upper * 1.15).roundToInt() && maxBoostAvail <= 100)
        lockedAeExposureNs = clampedExp
        lockedAeIso = iso
        lockedAePostRawBoost = safeBoost
        lockedAeEvSteps = evSteps
        lockedAeUseManualHold = useManualHold && !isoClampedUnrecoverable
        lockedAeHoldActive = true
    }

    // Round 207: Closed-loop continuous metering state for Shutter-Priority (Tv), ISO-Priority (Av), and M meter
    @Volatile private var priorityAeSeq: Long = 0L
    @Volatile private var priorityAeNeutralBaseLinY: Double = 0.0
    @Volatile private var priorityAeExpectedTag: String? = null
    @Volatile private var priorityAeWaitingApply: Boolean = false
    @Volatile private var priorityAeApplySubmittedMs: Long = 0L
    @Volatile private var priorityAeTagMatchedFrames: Int = 0
    @Volatile private var priorityAeTagLastExpNs: Long = 0L
    @Volatile private var priorityAeTagLastIso: Int = 0
    @Volatile private var priorityAeConfirmedTs: Long = 0L
    @Volatile private var priorityAeCmdExpNs: Long = 0L
    @Volatile private var priorityAeCmdIso: Int = 0
    @Volatile private var priorityAeLastStepMs: Long = 0L
    @Volatile private var priorityAeLastDir: Int = 0
    @Volatile private var priorityAeLastDirMs: Long = 0L
    @Volatile private var priorityAeHoldUntilMs: Long = 0L
    @Volatile private var priorityAeHoldRefY: Double = 0.0
    @Volatile private var priorityAeSpotActive: Boolean = false
    @Volatile private var priorityAeSpotX: Double = 0.5
    @Volatile private var priorityAeSpotY: Double = 0.5
    @Volatile private var priorityAePermanentConverging: Boolean = false
    @Volatile private var priorityAeContinuousDrag: Boolean = false
    @Volatile private var priorityAePermanentSteps: Int = 0
    @Volatile private var priorityAePermanentStartMs: Long = 0L
    @Volatile private var priorityAeMeterStatus: String = "ok"
    @Volatile private var priorityAeMeterDeltaEv: Double = 0.0
    @Volatile private var priorityAeSolvedCaptureExpNs: Long = 0L
    @Volatile private var priorityAeSolvedTotalIso: Int = 0
    @Volatile private var lastPushedMeterStatus: String = "ok"
    @Volatile private var lastPushedMeterDeltaEv: Double = 0.0

    private fun resolvePriorityPreviewMaxExpNs(effExpMinNs: Long, effExpMaxNs: Long): Long {
        val halCalibCapNs = if (activeHalMaxExpMs > 5.0) {
            (activeHalMaxExpMs * 1_000_000.0).roundToLong().coerceAtLeast(effExpMinNs)
        } else {
            Long.MAX_VALUE
        }
        val runtimeCapNs = spotAeHalPreviewMaxExpNs.coerceAtLeast(16_666_666L)
        return min(100_000_000L, min(halCalibCapNs, runtimeCapNs)).coerceIn(effExpMinNs, effExpMaxNs)
    }

    private fun resetPriorityAeStateLocked() {
        priorityAeSeq += 1L
        priorityAeNeutralBaseLinY = 0.0
        priorityAeExpectedTag = null
        priorityAeWaitingApply = false
        priorityAeApplySubmittedMs = 0L
        priorityAeTagMatchedFrames = 0
        priorityAeTagLastExpNs = 0L
        priorityAeTagLastIso = 0
        priorityAeConfirmedTs = 0L
        priorityAeCmdExpNs = 0L
        priorityAeCmdIso = 0
        priorityAeLastStepMs = 0L
        priorityAeLastDir = 0
        priorityAeLastDirMs = 0L
        priorityAeHoldUntilMs = 0L
        priorityAeHoldRefY = 0.0
        priorityAeSpotActive = false
        priorityAeSpotX = 0.5
        priorityAeSpotY = 0.5
        priorityAePermanentConverging = false
        priorityAeContinuousDrag = false
        priorityAePermanentSteps = 0
        priorityAePermanentStartMs = 0L
        priorityAeMeterStatus = "ok"
        priorityAeMeterDeltaEv = 0.0
        priorityAeSolvedCaptureExpNs = 0L
        priorityAeSolvedTotalIso = 0
    }

    private fun captureManualAnchorFromAuto() {
        val (_, seedExp, seedIsoBoost) = captureCurrentPreviewSeedLocked()
        val effPreviewIso = seedIsoBoost.first.toDouble() * (seedIsoBoost.second.coerceIn(100, 1600) / 100.0)
        manualAnchorProduct = (seedExp.toDouble() * effPreviewIso).coerceAtLeast(1.0)
        manualAnchorEvSteps = evSteps
        val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
        val seedLinY = lastPreviewAvgLinY.coerceIn(0.025, 0.45)
        priorityAeNeutralBaseLinY = (seedLinY / 2.0.pow(evSteps.toDouble() * evStep)).coerceIn(0.015, 0.55)
        priorityAeSeq += 1L
        priorityAeWaitingApply = false
        priorityAeExpectedTag = null
        priorityAeConfirmedTs = 0L
        priorityAeLastStepMs = 0L
        priorityAeLastDir = 0
        priorityAeLastDirMs = 0L
        priorityAeHoldUntilMs = 0L
        priorityAeHoldRefY = 0.0
        priorityAeMeterStatus = "ok"
        priorityAeMeterDeltaEv = 0.0
        priorityAeSolvedCaptureExpNs = seedExp
        priorityAeSolvedTotalIso = effPreviewIso.roundToInt().coerceAtLeast(1)
        priorityAeCmdExpNs = seedExp
        priorityAeCmdIso = seedIsoBoost.first
        priorityAePermanentConverging = false
        priorityAeContinuousDrag = false
        priorityAePermanentSteps = 0
        priorityAePermanentStartMs = 0L
        if (lockMode == AfAeLockMode.AUTO) {
            priorityAeSpotActive = false
        }
    }

    private fun currentTargetManualProduct(): Double {
        val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
        val evDeltaStops = (evSteps - manualAnchorEvSteps) * evStep
        return (manualAnchorProduct * 2.0.pow(evDeltaStops)).coerceAtLeast(1.0)
    }

    private fun recomputeLinkedManualValues() {
        val targetProduct = currentTargetManualProduct()
        val mShutter = manualShutterNs
        val mIso = manualIso
        if (mShutter != null && mShutter > 0L && mIso == null) {
            val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
            val (minIso, maxTotalIso) = resolveEffectiveIsoRange()
            val clampedExp = mShutter.coerceIn(effExpMinNs, effExpMaxNs)
            autoCompensatedTotalIso = (targetProduct / clampedExp.toDouble())
                .coerceIn(minIso.toDouble(), maxTotalIso.toDouble())
            priorityAeSolvedCaptureExpNs = clampedExp
            priorityAeSolvedTotalIso = autoCompensatedTotalIso.roundToInt().coerceIn(minIso, maxTotalIso)
        } else if (mShutter == null && mIso != null && mIso > 0) {
            val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
            val (minIso, maxTotalIso) = resolveEffectiveIsoRange()
            val clampedIso = mIso.coerceIn(minIso, maxTotalIso)
            autoCompensatedShutterNs = (targetProduct / clampedIso.toDouble())
                .coerceIn(effExpMinNs.toDouble(), effExpMaxNs.toDouble())
            priorityAeSolvedCaptureExpNs = autoCompensatedShutterNs.roundToLong().coerceIn(effExpMinNs, effExpMaxNs)
            priorityAeSolvedTotalIso = clampedIso
        } else if (mShutter != null && mShutter > 0L && mIso != null && mIso > 0) {
            priorityAeSolvedCaptureExpNs = mShutter
            priorityAeSolvedTotalIso = mIso
        }
    }

    private val applyManualShutterRunnable = Runnable {
        if (!hasPendingManualShutter) return@Runnable
        hasPendingManualShutter = false
        cancelSplitAeRelock()
        val wasInAuto = (manualShutterNs == null && manualIso == null)
        if (pendingManualShutterNs != null) clearAutoDarkSlowShutter()
        manualShutterNs = pendingManualShutterNs
        if (manualShutterNs != null) {
            clearLockedAeSnapshot()
        }
        if (wasInAuto && manualShutterNs != null) {
            captureManualAnchorFromAuto()
        } else if (manualShutterNs == null && manualIso == null) {
            resetPriorityAeStateLocked()
        } else {
            priorityAeWaitingApply = false
            priorityAeConfirmedTs = 0L
            priorityAeHoldUntilMs = 0L
        }
        recomputeLinkedManualValues()
        if (!isZslRingActive()) {
            clearZslRing()
        }
        updateRepeatingPreview(triggerAf = false)
    }

    @Volatile private var pendingManualIso: Int? = null
    @Volatile private var hasPendingManualIso: Boolean = false
    private val applyManualIsoRunnable = Runnable {
        if (!hasPendingManualIso) return@Runnable
        hasPendingManualIso = false
        cancelSplitAeRelock()
        val wasInAuto = (manualShutterNs == null && manualIso == null)
        if (pendingManualIso != null) clearAutoDarkSlowShutter()
        manualIso = pendingManualIso
        if (manualIso != null) {
            clearLockedAeSnapshot()
        }
        if (wasInAuto && manualIso != null) {
            captureManualAnchorFromAuto()
        } else if (manualShutterNs == null && manualIso == null) {
            resetPriorityAeStateLocked()
        } else {
            priorityAeWaitingApply = false
            priorityAeConfirmedTs = 0L
            priorityAeHoldUntilMs = 0L
        }
        recomputeLinkedManualValues()
        if (!isZslRingActive()) {
            clearZslRing()
        }
        updateRepeatingPreview(triggerAf = false)
    }

    private data class ZslRawFrame(
        val timestamp: Long,
        val width: Int,
        val height: Int,
        var bytes: ByteArray,
    ) {
        fun release() {
            bytes = ByteArray(0)
        }
    }

    // Scheme B: Application-level Zero-Shutter-Lag (ZSL) 4-frame RAW ring buffer
    // Copies compact 16-bit RAW_SENSOR bytes immediately and releases the HAL Image slot
    // so we can retain 4 pre-shutter frames without starving Camera2 ImageReader.
    @Volatile private var zslRingEnabled: Boolean = true
    @Volatile private var zslFallbackDisabled: Boolean = false
    private val onDemandCaptureWaiting = AtomicBoolean(false)
    private val hdrBurstWaiting = AtomicBoolean(false)
    private val hdrBurstLock = Object()
    private var hdrBurstExpected: Int = 0
    private var hdrBurstBaseFrames: MutableList<Pair<ZslRawFrame, TotalCaptureResult>> = mutableListOf()
    private var hdrBurstTargetTimestamps: MutableSet<Long> = mutableSetOf()
    private var hdrBurstImagesByTs: MutableMap<Long, ZslRawFrame> = mutableMapOf()
    private var hdrBurstResultsByTs: MutableMap<Long, TotalCaptureResult> = mutableMapOf()
    private var hdrBurstEarlyImages: java.util.ArrayDeque<ZslRawFrame> = java.util.ArrayDeque()
    // Round 149: Multi-frame JPEG HDR burst state (non-RAW lenses -> Bayer Float32 .pmdng)
    private data class CapturedJpegFrame(
        val timestamp: Long,
        val bytes: ByteArray,
        val width: Int,
        val height: Int,
    )
    private var hdrBurstIsJpeg: Boolean = false
    private var hdrBurstJpegByTs: MutableMap<Long, CapturedJpegFrame> = mutableMapOf()
    private var hdrBurstEarlyJpegs: java.util.ArrayDeque<CapturedJpegFrame> = java.util.ArrayDeque()
    private var hdrBurstPlannedExpByTs: MutableMap<Long, Double> = mutableMapOf()
    private var hdrBurstPlannedExpList: List<Double> = emptyList()
    private var hdrBurstIncludeGps: Boolean = true
    private var hdrBurstExtendStops: Int = 3
    private var hdrBurstCaptureMs: Long = 0L
    private var pendingCaptureTimestampMs: Long = 0L
    private var hdrBurstCallback: ((Map<String, Any?>?, String?) -> Unit)? = null
    private var hdrBurstCustomFinishHook: ((Boolean) -> Unit)? = null
    private var hdrBurstTimeoutRunnable: Runnable? = null

    private val zslLock = Object()
    private val zslImages = java.util.ArrayDeque<Pair<Long, ZslRawFrame>>()
    private val zslResults = java.util.ArrayDeque<Pair<Long, TotalCaptureResult>>()
    @Volatile private var lastZslCaptureHit: Boolean = false
    @Volatile private var lastZslCaptureAgeMs: Long = -1L
    @Volatile private var lastRawBufferDiag: String = "none"
    @Volatile private var lastRawBufferCorrupt: Boolean = false

    /**
     * Inspects a RAW_SENSOR Image plane for OEM HAL stride/packing/truncation corruption
     * (e.g., pixelStride != 2, buffer smaller than expected, or >18% trailing zero rows).
     */
    private fun inspectRawImageCorruption(img: Image): Pair<Boolean, String> {
        return try {
            val w = img.width
            val h = img.height
            val plane = img.planes[0]
            val buf = plane.buffer.duplicate()
            val rowStride = plane.rowStride
            val pixelStride = plane.pixelStride
            val limit = buf.limit()
            val rowBytes = w * 2
            val expectedCompact = w.toLong() * h.toLong() * 2L
            val expectedStrided = if (h > 0) (h - 1).toLong() * rowStride.toLong() + rowBytes.toLong() else 0L

            var zeroRows = 0
            var sampledRows = 0
            val stepY = max(1, h / 64)
            val stepX = max(1, w / 32)
            var y = 0
            while (y < h) {
                sampledRows++
                val base = y * rowStride
                if (base + rowBytes > limit) {
                    zeroRows++
                } else {
                    var nonZero = false
                    var x = 0
                    while (x < w) {
                        val p = base + x * 2
                        if (p + 1 < limit) {
                            val v = (buf.get(p).toInt() and 0xFF) or ((buf.get(p + 1).toInt() and 0xFF) shl 8)
                            if (v != 0) {
                                nonZero = true
                                break
                            }
                        }
                        x += stepX
                    }
                    if (!nonZero) zeroRows++
                }
                y += stepY
            }
            val zeroFrac = if (sampledRows > 0) zeroRows.toDouble() / sampledRows.toDouble() else 0.0
            val corrupt = (pixelStride != 2) ||
                (rowStride < rowBytes) ||
                (limit.toLong() < expectedCompact) ||
                (limit.toLong() < expectedStrided && zeroFrac > 0.12) ||
                (zeroFrac > 0.18)
            val diag = String.format(
                Locale.US,
                "size=%dx%d rs=%d ps=%d buf=%d expCompact=%d expStrided=%d zeroRows=%.1f%% corrupt=%s",
                w, h, rowStride, pixelStride, limit, expectedCompact, expectedStrided, zeroFrac * 100.0, corrupt
            )
            Pair(corrupt, diag)
        } catch (t: Throwable) {
            Pair(false, "inspectErr=${t.message}")
        }
    }

    /**
     * Detects severe single-side solid-black bands (>20% edge rows/cols all black) on an upright
     * RGBA8 sub-preview frame to catch OEM YUV_420_888 stride/layout corruption on front cameras.
     */
    private fun inspectSubPreviewCorruption(snap: SubPreviewFrame?): Pair<Boolean, Double> {
        if (snap == null || snap.width < 16 || snap.height < 16) return Pair(false, 0.0)
        val w = snap.width
        val h = snap.height
        val rgba = snap.rgba
        if (rgba.size < w * h * 4) return Pair(true, 1.0)

        fun colIsBlack(x: Int): Boolean {
            val step = max(1, h / 32)
            var y = 0
            while (y < h) {
                val idx = (y * w + x) * 4
                val r = rgba[idx].toInt() and 0xFF
                val g = rgba[idx + 1].toInt() and 0xFF
                val b = rgba[idx + 2].toInt() and 0xFF
                if (r > 3 || g > 3 || b > 3) return false
                y += step
            }
            return true
        }

        fun rowIsBlack(y: Int): Boolean {
            val step = max(1, w / 32)
            var x = 0
            while (x < w) {
                val idx = (y * w + x) * 4
                val r = rgba[idx].toInt() and 0xFF
                val g = rgba[idx + 1].toInt() and 0xFF
                val b = rgba[idx + 2].toInt() and 0xFF
                if (r > 3 || g > 3 || b > 3) return false
                x += step
            }
            return true
        }

        var rightBlack = 0
        for (x in w - 1 downTo 0) { if (colIsBlack(x)) rightBlack++ else break }
        var leftBlack = 0
        for (x in 0 until w) { if (colIsBlack(x)) leftBlack++ else break }
        var botBlack = 0
        for (y in h - 1 downTo 0) { if (rowIsBlack(y)) botBlack++ else break }
        var topBlack = 0
        for (y in 0 until h) { if (rowIsBlack(y)) topBlack++ else break }

        val maxBorderFrac = max(
            max(rightBlack, leftBlack).toDouble() / w.toDouble(),
            max(botBlack, topBlack).toDouble() / h.toDouble(),
        )
        // Only flag as single-side corruption when frame is NOT uniformly black (blackScreen handles all-black)
        val corrupt = maxBorderFrac in 0.20..0.92
        return Pair(corrupt, maxBorderFrac)
    }

    private fun copyCompactRaw16AndClose(img: Image): ZslRawFrame? {
        return try {
            val w = img.width
            val h = img.height
            val ts = img.timestamp
            val plane = img.planes[0]
            val buf = plane.buffer
            val rowStride = plane.rowStride
            val pixelStride = plane.pixelStride
            val rowBytes = w * 2
            val limit = buf.limit()
            val expectedCompact = w.toLong() * h.toLong() * 2L
            val expectedStrided = if (h > 0) (h - 1).toLong() * rowStride.toLong() + rowBytes.toLong() else 0L
            val out = ByteArray(rowBytes * h)
            var copiedRows = 0
            if (rowStride == rowBytes && buf.remaining() >= out.size) {
                buf.get(out, 0, out.size)
                copiedRows = h
            } else {
                val dup = buf.duplicate()
                for (row in 0 until h) {
                    val srcPos = row * rowStride
                    if (srcPos + rowBytes > dup.limit()) break
                    dup.position(srcPos)
                    dup.get(out, row * rowBytes, rowBytes)
                    copiedRows++
                }
            }
            val truncated = copiedRows < (h * 0.90).toInt()
            lastRawBufferCorrupt = (pixelStride != 2) || (rowStride < rowBytes) || (limit.toLong() < expectedCompact) || truncated
            lastRawBufferDiag = "size=${w}x${h} rs=$rowStride ps=$pixelStride buf=$limit expCompact=$expectedCompact expStrided=$expectedStrided copied=$copiedRows/$h corrupt=$lastRawBufferCorrupt"
            ZslRawFrame(ts, w, h, out)
        } catch (_: Throwable) {
            null
        } finally {
            try { img.close() } catch (_: Exception) {}
        }
    }

    // Rolling preview FPS telemetry for diagnostics
    @Volatile private var lastPreviewFrameNano: Long = 0L
    @Volatile private var emaPreviewFrameDeltaMs: Double = 0.0
    @Volatile private var previewFrameCount: Long = 0L

    private fun isZslRingActive(): Boolean {
        if (!activeSupportsRaw || !zslRingEnabled || zslFallbackDisabled) return false
        val m = manualShutterNs
        if (m != null && m > 100_000_000L) return false
        if (m == null && manualIso != null && autoCompensatedShutterNs > 100_000_000.0) return false
        return true
    }

    private fun clearZslRing() {
        synchronized(zslLock) {
            zslImages.clear()
            zslResults.clear()
        }
    }

    private fun handleStillReaderImage(reader: ImageReader) {
        val img = reader.acquireNextImage() ?: return
        if (hdrBurstWaiting.get()) {
            if (hdrBurstIsJpeg) {
                val jpegFrame = try {
                    val ts = img.timestamp
                    val w = img.width
                    val h = img.height
                    val buf = img.planes[0].buffer
                    val bytes = ByteArray(buf.remaining())
                    buf.get(bytes)
                    CapturedJpegFrame(ts, bytes, w, h)
                } catch (_: Throwable) {
                    null
                } finally {
                    try { img.close() } catch (_: Throwable) {}
                }
                if (jpegFrame != null) {
                    synchronized(hdrBurstLock) {
                        if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                            val matchedTs = hdrBurstTargetTimestamps.firstOrNull { ts ->
                                !hdrBurstJpegByTs.containsKey(ts) && abs(ts - jpegFrame.timestamp) <= 15_000_000L
                            }
                            if (matchedTs != null) {
                                hdrBurstJpegByTs[matchedTs] = jpegFrame
                                tryFinishHdrBurstLocked()
                            } else {
                                hdrBurstEarlyJpegs.addLast(jpegFrame)
                                while (hdrBurstEarlyJpegs.size > 16) {
                                    hdrBurstEarlyJpegs.removeFirst()
                                }
                                tryFinishHdrBurstLocked()
                            }
                        }
                    }
                }
                return
            }
            val rawFrame = copyCompactRaw16AndClose(img)
            if (rawFrame != null) {
                synchronized(hdrBurstLock) {
                    if (hdrBurstWaiting.get()) {
                        val matchedTs = hdrBurstTargetTimestamps.firstOrNull { ts ->
                            abs(ts - rawFrame.timestamp) <= 5_000_000L
                        }
                        if (matchedTs != null) {
                            hdrBurstImagesByTs[matchedTs] = rawFrame
                            tryFinishHdrBurstLocked()
                        } else {
                            // Hold briefly in case onImageAvailable fired slightly ahead of onCaptureStarted;
                            // stale in-flight ZSL repeating frames with older timestamps will be ignored.
                            hdrBurstEarlyImages.addLast(rawFrame)
                            while (hdrBurstEarlyImages.size > 12) {
                                hdrBurstEarlyImages.removeFirst()
                            }
                        }
                    }
                }
            }
            return
        }
        if (onDemandCaptureWaiting.get()) {
            onStillImageAvailable(img)
            return
        }
        if (isZslRingActive()) {
            val rawFrame = copyCompactRaw16AndClose(img) ?: return
            val maxZslFrames = if (rawFrame.width.toLong() * rawFrame.height.toLong() > 24_000_000L) 4 else 6
            synchronized(zslLock) {
                zslImages.addLast(Pair(rawFrame.timestamp, rawFrame))
                while (zslImages.size > maxZslFrames) {
                    zslImages.removeFirst().second.release()
                }
            }
        } else {
            try { img.close() } catch (_: Exception) {}
        }
    }

    private fun popMatchedZslFrames(
        maxCount: Int,
        minSensorTs: Long = 0L,
    ): List<Triple<ZslRawFrame, TotalCaptureResult, Long>> {
        val out = mutableListOf<Triple<ZslRawFrame, TotalCaptureResult, Long>>()
        synchronized(zslLock) {
            if (zslImages.isEmpty() || zslResults.isEmpty()) return out
            while (out.size < maxCount && zslImages.isNotEmpty()) {
                val list = zslImages.toList()
                var found: Triple<ZslRawFrame, TotalCaptureResult, Long>? = null
                for (i in list.indices.reversed()) {
                    val (imgTs, frame) = list[i]
                    if (minSensorTs > 0L && imgTs < minSensorTs) continue
                    var bestRes: TotalCaptureResult? = null
                    var bestDiff = Long.MAX_VALUE
                    for ((resTs, res) in zslResults) {
                        if (minSensorTs > 0L && resTs < minSensorTs) continue
                        val diff = abs(resTs - imgTs)
                        if (diff < bestDiff) {
                            bestDiff = diff
                            bestRes = res
                        }
                    }
                    if (bestRes != null && bestDiff <= 20_000_000L) {
                        val it = zslImages.iterator()
                        while (it.hasNext()) {
                            if (it.next().second === frame) {
                                it.remove()
                                break
                            }
                        }
                        val ageMs = ((System.nanoTime() - imgTs) / 1_000_000L).coerceAtLeast(0L)
                        found = Triple(frame, bestRes, ageMs)
                        break
                    }
                }
                if (found != null) {
                    out.add(found)
                } else if (out.isEmpty() && minSensorTs <= 0L) {
                    val (imgTs, newestFrame) = zslImages.removeLast()
                    val newestRes = zslResults.peekLast()
                    if (newestRes != null) {
                        val ageMs = ((System.nanoTime() - imgTs) / 1_000_000L).coerceAtLeast(0L)
                        out.add(Triple(newestFrame, newestRes.second, ageMs))
                    }
                    break
                } else {
                    break
                }
            }
        }
        return out
    }

    private fun popMatchedZslFrame(minSensorTs: Long = 0L): Triple<ZslRawFrame, TotalCaptureResult, Long>? {
        return popMatchedZslFrames(1, minSensorTs = minSensorTs).firstOrNull()
    }

    // Round 201: Non-Qualcomm & OEM Camera2 platform fingerprint + policy engine
    private data class CameraPlatformProfile(
        val socFamily: String,       // QUALCOMM / MEDIATEK / EXYNOS / TENSOR / KIRIN / UNISOC / UNKNOWN
        val socManufacturer: String,
        val socModel: String,
        val hardware: String,
        val board: String,
        val platformProp: String,
        val manufacturer: String,
        val brand: String,
        val romLabel: String,
    )

    private data class CameraPlatformPolicy(
        val preferStandaloneOverPhysicalRaw: Boolean,
        val avoidPhysicalPreviewBinding: Boolean,
        val disableVideoStabOnPhysicalSub: Boolean,
        val closeCooldownMs: Long,
        val conservativeZsl: Boolean,
        val allowHiddenIdProbing: Boolean,
        val blockManualCcmWhenAwbAuto: Boolean,
    )

    private fun readSystemPropertySafe(key: String): String {
        return try {
            val cls = Class.forName("android.os.SystemProperties")
            val get = cls.getMethod("get", String::class.java, String::class.java)
            (get.invoke(null, key, "") as? String)?.trim() ?: ""
        } catch (_: Throwable) {
            ""
        }
    }

    private val platformProfile: CameraPlatformProfile by lazy {
        val socMfg = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MANUFACTURER.orEmpty().trim() else ""
        val socModel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MODEL.orEmpty().trim() else ""
        val hw = Build.HARDWARE.orEmpty().trim()
        val board = Build.BOARD.orEmpty().trim()
        val platformProp = readSystemPropertySafe("ro.board.platform")
        val mfg = Build.MANUFACTURER.orEmpty().trim()
        val brand = Build.BRAND.orEmpty().trim()
        val probeBlob = listOf(socModel, hw, board, platformProp, socMfg).joinToString(" ").lowercase(Locale.US)

        val socFamily = when {
            probeBlob.contains("tensor") || probeBlob.contains("gs201") || probeBlob.contains("gs101") ||
                probeBlob.contains("zuma") || probeBlob.contains("laguna") -> "TENSOR"
            probeBlob.contains("mediatek") || Regex("\\bmt6\\d{3}|\\bmt8\\d{3}|dimensity").containsMatchIn(probeBlob) -> "MEDIATEK"
            probeBlob.contains("exynos") || Regex("\\bs5e\\d{4}|\\berd\\d{4}|\\be99\\d{2}").containsMatchIn(probeBlob) ||
                socMfg.equals("Samsung", ignoreCase = true) -> "EXYNOS"
            probeBlob.contains("kirin") || probeBlob.contains("hisilicon") ||
                Regex("\\bhi36\\d{2}|\\bhi62\\d{2}|\\bhisi").containsMatchIn(probeBlob) -> "KIRIN"
            probeBlob.contains("unisoc") || probeBlob.contains("spreadtrum") || probeBlob.contains("ums9") -> "UNISOC"
            probeBlob.contains("qualcomm") || probeBlob.contains("qti") ||
                Regex("\\bsm\\d{4}|\\bsdm\\d{3}|\\bqcom|snapdragon|kalama|pineapple|sun\\b|lahaina|taro").containsMatchIn(probeBlob) -> "QUALCOMM"
            else -> "UNKNOWN"
        }

        val harmonyBrand = try {
            val cls = Class.forName("com.huawei.system.BuildEx")
            (cls.getMethod("getOsBrand").invoke(null) as? String)?.trim() ?: ""
        } catch (_: Throwable) {
            ""
        }
        val harmonyVer = readSystemPropertySafe("hw_sc.build.platform.version")
        val emuiVer = readSystemPropertySafe("ro.build.version.emui")
        val magicVer = readSystemPropertySafe("ro.build.version.magic")
        val vivoOsName = readSystemPropertySafe("ro.vivo.os.name")
        val vivoOsVer = readSystemPropertySafe("ro.vivo.os.version")
        val vivoDisp = readSystemPropertySafe("ro.vivo.os.build.display.id")
        val oplusVer = readSystemPropertySafe("ro.build.version.oplusrom").ifEmpty { readSystemPropertySafe("ro.build.version.opporom") }
        val hyperVer = readSystemPropertySafe("ro.mi.os.version.name")
        val miuiVer = readSystemPropertySafe("ro.miui.ui.version.name")

        val romLabel = when {
            harmonyBrand.equals("harmony", ignoreCase = true) || harmonyVer.isNotEmpty() ->
                "HarmonyOS${if (harmonyVer.isNotEmpty()) " $harmonyVer" else ""}"
            magicVer.isNotEmpty() -> "MagicOS $magicVer"
            emuiVer.isNotEmpty() -> emuiVer
            vivoDisp.isNotEmpty() || vivoOsName.isNotEmpty() ->
                listOf(vivoDisp.ifEmpty { vivoOsName }, vivoOsVer).filter { it.isNotEmpty() }.joinToString(" ")
            oplusVer.isNotEmpty() -> "ColorOS/OPlus $oplusVer"
            hyperVer.isNotEmpty() -> "HyperOS $hyperVer"
            miuiVer.isNotEmpty() -> "MIUI $miuiVer"
            mfg.equals("Samsung", ignoreCase = true) -> "OneUI"
            mfg.equals("Google", ignoreCase = true) -> "Pixel"
            else -> "Android ${Build.VERSION.RELEASE}"
        }

        CameraPlatformProfile(
            socFamily = socFamily,
            socManufacturer = socMfg.ifEmpty { "n/a" },
            socModel = socModel.ifEmpty { "n/a" },
            hardware = hw.ifEmpty { "n/a" },
            board = board.ifEmpty { "n/a" },
            platformProp = platformProp.ifEmpty { "n/a" },
            manufacturer = mfg.ifEmpty { "n/a" },
            brand = brand.ifEmpty { "n/a" },
            romLabel = romLabel,
        )
    }

    private val platformPolicy: CameraPlatformPolicy by lazy {
        val prof = platformProfile
        val mfgLow = prof.manufacturer.lowercase(Locale.US)
        val isVivo = mfgLow.contains("vivo") || mfgLow.contains("iqoo")
        val isOppoGroup = mfgLow.contains("oppo") || mfgLow.contains("oneplus") || mfgLow.contains("realme")
        val isXiaomi = mfgLow.contains("xiaomi") || mfgLow.contains("redmi") || mfgLow.contains("poco")
        val isHonor = mfgLow.contains("honor")
        val isSamsung = mfgLow.contains("samsung")
        val isMediatek = prof.socFamily == "MEDIATEK"
        val isExynos = prof.socFamily == "EXYNOS"
        val isTensor = prof.socFamily == "TENSOR"
        val isKirin = prof.socFamily == "KIRIN"

        val preferStandalone = isMediatek || isVivo || isOppoGroup || isXiaomi
        val avoidPhysPreview = isMediatek || isVivo || isKirin || isHonor
        val cooldownMs = when {
            isMediatek || isVivo -> 350L
            isExynos || isKirin -> 300L
            else -> 0L
        }
        val conservativeZsl = isExynos || (isSamsung && Build.MODEL.orEmpty().uppercase(Locale.US).let {
            it.contains("SM-S90") || it.contains("SM-S92") || it.contains("SM-F936")
        })
        CameraPlatformPolicy(
            preferStandaloneOverPhysicalRaw = preferStandalone,
            avoidPhysicalPreviewBinding = avoidPhysPreview,
            disableVideoStabOnPhysicalSub = true,
            closeCooldownMs = cooldownMs,
            conservativeZsl = conservativeZsl,
            allowHiddenIdProbing = !isTensor,
            blockManualCcmWhenAwbAuto = prof.socFamily != "QUALCOMM",
        )
    }

    @Volatile private var lastOpenFallbackEvent: String? = null

    private fun normalizeCameraAndPhysicalId(rawOpenId: String, rawPhysId: String?): Pair<String, String?> {
        var base = rawOpenId.trim()
        var phys = rawPhysId?.trim()?.takeIf { it.isNotBlank() }
        if (base.contains("@phys_")) {
            val parsedPhys = base.substringAfter("@phys_").substringBefore("_").takeIf { it.isNotBlank() }
            base = base.substringBefore("@phys_")
            if (phys == null) phys = parsedPhys
        }
        if (base.contains("@zoom_")) {
            base = base.substringBefore("@zoom_")
        }
        if (base.endsWith("_jpg")) {
            base = base.removeSuffix("_jpg")
        }
        return Pair(base, phys)
    }
    private val failedLensIds = java.util.Collections.synchronizedSet(HashSet<String>())
    private val failedRawLensIds = java.util.Collections.synchronizedSet(HashSet<String>())
    @Volatile private var lastWorkingLensId: String? = null

    // Pending still capture sync
    private val captureLock = Object()
    private var pendingStillImage: Image? = null
    private var pendingStillResult: TotalCaptureResult? = null
    private var pendingStillCallback: ((Map<String, Any?>?, String?) -> Unit)? = null
    private var pendingIncludeGps: Boolean = true

    private fun ensureCameraThread() {
        if (cameraThread == null || !cameraThread!!.isAlive) {
            cameraThread = HandlerThread("PhotonCamera2", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply {
                start()
            }
            cameraHandler = Handler(cameraThread!!.looper)
        }
        if (subPreviewThread == null || !subPreviewThread!!.isAlive) {
            subPreviewThread = HandlerThread("PhotonSubPreview", Process.THREAD_PRIORITY_DEFAULT).apply {
                start()
            }
            subPreviewHandler = Handler(subPreviewThread!!.looper)
        }
    }

    fun setSubpreviewFps(fps: Int, targetShortSide: Int? = null) {
        val clamped = fps.coerceIn(5, 15)
        subPreviewIntervalMs = maxOf(30L, minOf(65L, 1000L / (clamped + 4)))
        if (targetShortSide != null) {
            subPreviewTargetShortSide = targetShortSide.coerceIn(120, 320)
        }
    }

    @Volatile private var antibandingMode: String = "auto"

    fun setAntibandingMode(mode: String) {
        val norm = when (mode.lowercase(Locale.US)) {
            "50hz", "50" -> "50hz"
            "60hz", "60" -> "60hz"
            "off", "none" -> "off"
            else -> "auto"
        }
        antibandingMode = norm
        cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
    }

    private fun resolveAntibandingCaptureMode(chars: CameraCharacteristics?): Int {
        val avail = chars?.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_ANTIBANDING_MODES)
            ?: return CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_AUTO
        fun has(m: Int) = avail.any { it == m }
        val desired = when (antibandingMode) {
            "off" -> CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_OFF
            "50hz" -> CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_50HZ
            "60hz" -> CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_60HZ
            else -> CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_AUTO
        }
        if (has(desired)) return desired
        if (desired == CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_AUTO) {
            val country = Locale.getDefault().country.uppercase(Locale.US)
            val prefer60 = country in setOf("US", "CA", "TW", "KR", "MX", "PH", "BR", "CO", "SA")
            val fb = if (prefer60) CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_60HZ else CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_50HZ
            if (has(fb)) return fb
        }
        return avail.firstOrNull() ?: CameraMetadata.CONTROL_AE_ANTIBANDING_MODE_OFF
    }

    private fun snapShutterForAntibanding(expNs: Long, minExp: Long, maxExp: Long): Long {
        val halfCycleNs = when (antibandingMode) {
            "50hz" -> 10_000_000L
            "60hz" -> 8_333_333L
            else -> return expNs.coerceIn(minExp, maxExp)
        }
        if (expNs < halfCycleNs) return expNs.coerceIn(minExp, maxExp)
        val mult = max(1L, (expNs.toDouble() / halfCycleNs.toDouble()).roundToLong())
        return (mult * halfCycleNs).coerceIn(minExp, maxExp)
    }

    fun setCustomLenses(rawSlots: List<Map<String, Any?>>?) {
        failedLensIds.clear()
        failedRawLensIds.clear()
        if (rawSlots.isNullOrEmpty()) {
            customLensOverrides = null
            return
        }
        val needsFacingLookup = rawSlots.any { m ->
            val f = m["facing"]?.toString()?.lowercase(Locale.US)
            f != "front" && f != "back"
        }
        fun applySlots() {
            val mapped = mutableListOf<LensInfo>()
            for ((idx, m) in rawSlots.withIndex()) {
                val slotId = m["id"]?.toString()?.takeIf { it.isNotBlank() } ?: "custom_$idx"
                val label = m["label"]?.toString()?.takeIf { it.isNotBlank() } ?: "1x"
                val rawOpenCamId = m["openCameraId"]?.toString()?.takeIf { it.isNotBlank() } ?: continue
                val rawPhysId = m["physicalCameraId"]?.toString()?.takeIf { it.isNotBlank() }
                val (openCamId, physId) = normalizeCameraAndPhysicalId(rawOpenCamId, rawPhysId)
                val zoomOv = (m["zoomRatioOverride"] as? Number)?.toFloat()
                val supportsRaw = (m["supportsRaw"] as? Boolean) ?: false
                val focal35 = (m["focal35mm"] as? Number)?.toDouble() ?: 24.0
                val zoomRatio = (m["zoomRatio"] as? Number)?.toDouble() ?: (zoomOv?.toDouble() ?: (focal35 / 24.0))
                val wbR = ((m["wbGainR"] as? Number)?.toDouble() ?: 1.0).coerceIn(0.75, 1.35)
                val wbB = ((m["wbGainB"] as? Number)?.toDouble() ?: 1.0).coerceIn(0.75, 1.35)
                val oisSup = (m["oisSupported"] as? Boolean) ?: true
                val halMaxMs = ((m["halMaxExpMs"] as? Number)?.toDouble() ?: 0.0).coerceIn(0.0, 2000.0)
                val orientFix = m["orientationFix"]?.toString()?.takeIf {
                    it == "auto" || it == "flipV" || it == "rotate180" || it == "flipH"
                } ?: "auto"
                val facing = m["facing"]?.toString()?.lowercase(Locale.US)?.takeIf { it == "front" || it == "back" }
                    ?: try {
                        val fc = cameraManager.getCameraCharacteristics(openCamId).get(CameraCharacteristics.LENS_FACING)
                        if (fc == CameraCharacteristics.LENS_FACING_FRONT) "front" else "back"
                    } catch (_: Exception) { "back" }
                val cand = LensCandidate(
                    id = m["candidateId"]?.toString()?.takeIf { it.isNotBlank() } ?: slotId,
                    openCameraId = openCamId,
                    supportsRaw = supportsRaw,
                    focal35mm = focal35,
                    maxPixels = (m["maxPixels"] as? Number)?.toLong() ?: 12_000_000L,
                    score = 100_000 - idx,
                    zoomRatioOverride = zoomOv,
                    physicalCameraId = physId,
                    wbGainR = wbR,
                    wbGainB = wbB,
                    facing = facing,
                    oisSupported = oisSup,
                    halMaxExpMs = halMaxMs,
                    orientationFix = orientFix,
                )
                mapped.add(
                    LensInfo(
                        id = slotId,
                        label = label,
                        zoomRatio = zoomRatio,
                        supportsRaw = supportsRaw,
                        focal35mm = focal35,
                        candidates = listOf(cand),
                        facing = facing,
                    )
                )
            }
            customLensOverrides = if (mapped.isNotEmpty()) mapped else null
        }
        if (needsFacingLookup) {
            ensureCameraThread()
            cameraHandler?.post { applySlots() } ?: applySlots()
        } else {
            applySlots()
        }
    }

    // Round 200 (v1.3.6): Shared OEM hidden physical camera ID probe list
    // Covers vivo/OPPO/Xiaomi/Honor/OnePlus/Samsung numeric IDs omitted from cameraIdList.
    private val oemHiddenCameraIdProbes: List<String> = buildList {
        for (i in 2..15) add(i.toString())
        for (i in 20..23) add(i.toString())
        for (i in 50..55) add(i.toString())
        for (i in 60..63) add(i.toString())
    }

    fun listAllCameraCandidates(): List<Map<String, Any?>> {
        val out = mutableListOf<Map<String, Any?>>()
        try {
            val openableIds = cameraManager.cameraIdList
            // Estimate main wide focal length (~24mm eq) and physical focal length (mm)
            var baseFocal = 24.0
            var basePhysicalFocal = 0.0
            for (id in openableIds) {
                try {
                    val c = cameraManager.getCameraCharacteristics(id)
                    if (c.get(CameraCharacteristics.LENS_FACING) != CameraCharacteristics.LENS_FACING_BACK) continue
                    val focals = c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    val phys = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    if (focals != null && focals.isNotEmpty() && basePhysicalFocal <= 0.0 && focals[0] > 0f) {
                        basePhysicalFocal = focals[0].toDouble()
                    }
                    if (focals != null && focals.isNotEmpty() && phys != null && phys.width > 0f) {
                        val f35 = (focals[0].toDouble() / phys.width.toDouble()) * 36.0
                        if (f35 in 20.0..32.0) {
                            baseFocal = f35
                            if (focals[0] > 0f) basePhysicalFocal = focals[0].toDouble()
                            break
                        }
                    }
                } catch (_: Exception) {}
            }

            for (id in openableIds) {
                try {
                    val c = cameraManager.getCameraCharacteristics(id)
                    val lensFacing = c.get(CameraCharacteristics.LENS_FACING)
                    if (lensFacing != CameraCharacteristics.LENS_FACING_BACK &&
                        lensFacing != CameraCharacteristics.LENS_FACING_FRONT
                    ) continue
                    val facingStr = if (lensFacing == CameraCharacteristics.LENS_FACING_FRONT) "front" else "back"
                    val caps = c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                    val map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: continue
                    val rawSizes = map.getOutputSizes(ImageFormat.RAW_SENSOR)
                    val jpegSizes = map.getOutputSizes(ImageFormat.JPEG)
                    val hasRaw = caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) && !rawSizes.isNullOrEmpty()
                    val maxPx = max(
                        rawSizes?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L,
                        jpegSizes?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L,
                    )
                    val focals = c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    val phys = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    val focal35 = if (focals != null && focals.isNotEmpty() && phys != null && phys.width > 0f) {
                        (focals[0].toDouble() / phys.width.toDouble()) * 36.0
                    } else 24.0
                    val isLogical = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                        caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)
                    val ratio = (focal35 / baseFocal).coerceIn(0.3, 20.0)
                    out.add(
                        mapOf(
                            "candidateId" to id,
                            "openCameraId" to id,
                            "physicalCameraId" to null,
                            "zoomRatioOverride" to null,
                            "focal35mm" to focal35,
                            "zoomRatio" to ratio,
                            "maxPixels" to maxPx,
                            "supportsRaw" to hasRaw,
                            "isLogical" to isLogical,
                            "isPhysicalSub" to false,
                            "isHiddenId" to false,
                            "isZoomFallback" to false,
                            "facing" to facingStr,
                            "label" to (if (facingStr == "front") "前置" else formatZoomLabel(ratio)),
                        )
                    )
                    // Always provide a non-RAW JPEG fallback candidate for standalone RAW cameras
                    // (e.g. vivo S30 front camera where HAL writes packed RAW10 into RAW_SENSOR buffer).
                    if (hasRaw && !jpegSizes.isNullOrEmpty()) {
                        val jpgPx = jpegSizes.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: maxPx
                        out.add(
                            mapOf(
                                "candidateId" to "${id}_jpg",
                                "openCameraId" to id,
                                "physicalCameraId" to null,
                                "zoomRatioOverride" to null,
                                "focal35mm" to focal35,
                                "zoomRatio" to ratio,
                                "maxPixels" to jpgPx,
                                "supportsRaw" to false,
                                "isLogical" to isLogical,
                                "isPhysicalSub" to false,
                                "isHiddenId" to false,
                                "isZoomFallback" to false,
                                "facing" to facingStr,
                                "label" to (if (facingStr == "front") "前置" else formatZoomLabel(ratio)),
                            )
                        )
                    }
                    if (isLogical && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        val zoomRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                            c.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                        } else null
                        val minZ = zoomRange?.lower ?: 1.0f
                        val maxZ = zoomRange?.upper ?: (c.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1.0f)
                        val physIds = try { c.physicalCameraIds } catch (_: Exception) { emptySet() }
                        for (pid in physIds) {
                            try {
                                val pc = cameraManager.getCameraCharacteristics(pid)
                                val pFacing = pc.get(CameraCharacteristics.LENS_FACING)
                                if (pFacing != CameraCharacteristics.LENS_FACING_BACK &&
                                    pFacing != CameraCharacteristics.LENS_FACING_FRONT
                                ) continue
                                val pFacingStr = if (pFacing == CameraCharacteristics.LENS_FACING_FRONT) "front" else "back"
                                val pf = pc.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                                val pp = pc.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                                val pf35 = if (pf != null && pf.isNotEmpty() && pp != null && pp.width > 0f) {
                                    (pf[0].toDouble() / pp.width.toDouble()) * 36.0
                                } else focal35
                                val pMap = pc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                                val pRawPx = pMap?.getOutputSizes(ImageFormat.RAW_SENSOR)?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                                val pJpegPx = pMap?.getOutputSizes(ImageFormat.JPEG)?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                                val pCaps = pc.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                                val pHasRaw = hasRaw && pCaps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) && pRawPx > 0L
                                val rawZoom = (pf35 / baseFocal).toFloat().coerceIn(minZ, maxZ)
                                val pRatio = (pf35 / baseFocal).coerceIn(0.3, 20.0)
                                // Offer RAW physical route when supported, plus non-RAW logical-zoom route
                                if (pHasRaw) {
                                    out.add(
                                        mapOf(
                                            "candidateId" to "${id}@phys_${pid}_raw",
                                            "openCameraId" to id,
                                            "physicalCameraId" to pid,
                                            "zoomRatioOverride" to rawZoom.toDouble(),
                                            "focal35mm" to pf35,
                                            "zoomRatio" to pRatio,
                                            "maxPixels" to max(pRawPx, pJpegPx),
                                            "supportsRaw" to true,
                                            "isLogical" to true,
                                            "isPhysicalSub" to true,
                                            "isHiddenId" to false,
                                            "isZoomFallback" to false,
                                            "facing" to pFacingStr,
                                            "label" to (if (pFacingStr == "front") "前置" else formatZoomLabel(pRatio)),
                                        )
                                    )
                                }
                                out.add(
                                    mapOf(
                                        "candidateId" to "${id}@phys_${pid}_jpg",
                                        "openCameraId" to id,
                                        "physicalCameraId" to pid,
                                        "zoomRatioOverride" to rawZoom.toDouble(),
                                        "focal35mm" to pf35,
                                        "zoomRatio" to pRatio,
                                        "maxPixels" to max(pRawPx, pJpegPx),
                                        "supportsRaw" to false,
                                        "isLogical" to true,
                                        "isPhysicalSub" to true,
                                        "isHiddenId" to false,
                                        "isZoomFallback" to false,
                                        "facing" to pFacingStr,
                                        "label" to (if (pFacingStr == "front") "前置" else formatZoomLabel(pRatio)),
                                    )
                                )
                            } catch (_: Exception) {}
                        }
                    }
                } catch (_: Exception) {}
            }

            // Pass 2 (Round 200 / Round 201): Probe hidden OEM numeric camera IDs omitted from cameraIdList
            // (gated off on Google Tensor which strictly follows AOSP logical multi-camera exposure).
            val exposedSet = openableIds.toSet()
            if (platformPolicy.allowHiddenIdProbing) for (probeId in oemHiddenCameraIdProbes) {
                if (exposedSet.contains(probeId)) continue
                try {
                    val hc = cameraManager.getCameraCharacteristics(probeId)
                    val hFacing = hc.get(CameraCharacteristics.LENS_FACING)
                    if (hFacing != CameraCharacteristics.LENS_FACING_BACK &&
                        hFacing != CameraCharacteristics.LENS_FACING_FRONT
                    ) continue
                    val hFacingStr = if (hFacing == CameraCharacteristics.LENS_FACING_FRONT) "front" else "back"
                    val hMap = hc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: continue
                    val hRawSizes = hMap.getOutputSizes(ImageFormat.RAW_SENSOR)
                    val hJpegSizes = hMap.getOutputSizes(ImageFormat.JPEG)
                    val hCaps = hc.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                    val hHasRaw = hCaps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) && !hRawSizes.isNullOrEmpty()
                    val hRawPx = hRawSizes?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                    val hJpgPx = hJpegSizes?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                    val hMaxPx = max(hRawPx, hJpgPx)
                    // Skip low-res depth/macro/IR helper cameras (< 2MP)
                    if (hMaxPx < 2_000_000L) continue
                    val hFocals = hc.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    val hPhys = hc.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    val hFocal35 = if (hFocals != null && hFocals.isNotEmpty() && hPhys != null && hPhys.width > 0f) {
                        (hFocals[0].toDouble() / hPhys.width.toDouble()) * 36.0
                    } else if (hFocals != null && hFocals.isNotEmpty() && hFocals[0] > 0f && basePhysicalFocal > 0.0) {
                        (baseFocal * (hFocals[0].toDouble() / basePhysicalFocal)).coerceIn(10.0, 300.0)
                    } else 24.0
                    val hIsLogical = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                        hCaps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)
                    val hRatio = (hFocal35 / baseFocal).coerceIn(0.3, 20.0)
                    out.add(
                        mapOf(
                            "candidateId" to probeId,
                            "openCameraId" to probeId,
                            "physicalCameraId" to null,
                            "zoomRatioOverride" to null,
                            "focal35mm" to hFocal35,
                            "zoomRatio" to hRatio,
                            "maxPixels" to hMaxPx,
                            "supportsRaw" to hHasRaw,
                            "isLogical" to hIsLogical,
                            "isPhysicalSub" to false,
                            "isHiddenId" to true,
                            "isZoomFallback" to false,
                            "facing" to hFacingStr,
                            "label" to (if (hFacingStr == "front") "前置" else formatZoomLabel(hRatio)),
                        )
                    )
                    // Always pair hidden RAW sensor with an optical JPEG fallback on the same sensor
                    if (hHasRaw && hJpgPx > 0L) {
                        out.add(
                            mapOf(
                                "candidateId" to "${probeId}_jpg",
                                "openCameraId" to probeId,
                                "physicalCameraId" to null,
                                "zoomRatioOverride" to null,
                                "focal35mm" to hFocal35,
                                "zoomRatio" to hRatio,
                                "maxPixels" to hJpgPx,
                                "supportsRaw" to false,
                                "isLogical" to hIsLogical,
                                "isPhysicalSub" to false,
                                "isHiddenId" to true,
                                "isZoomFallback" to false,
                                "facing" to hFacingStr,
                                "label" to (if (hFacingStr == "front") "前置" else formatZoomLabel(hRatio)),
                            )
                        )
                    }
                } catch (_: Exception) {}
            }

            // Pass 3 fallback for OEM HALs (e.g. vivo) that hide physicalCameraIds and standalone
            // ultrawide/telephoto IDs from cameraIdList (or block opening hidden IDs at runtime)
            // while still exposing CONTROL_ZOOM_RATIO_RANGE.
            // Keep logical-zoom fallbacks available whenever no exposed standalone sensor exists for that bucket.
            val hasExposedStandaloneBackUw = out.any {
                (it["facing"] == "back") &&
                    (it["isHiddenId"] != true) &&
                    (it["isPhysicalSub"] != true) &&
                    (it["isZoomFallback"] != true) &&
                    (((it["zoomRatio"] as? Number)?.toDouble() ?: 1.0) < 0.85)
            }
            val hasExposedStandaloneBackTele = out.any {
                (it["facing"] == "back") &&
                    (it["isHiddenId"] != true) &&
                    (it["isPhysicalSub"] != true) &&
                    (it["isZoomFallback"] != true) &&
                    (((it["zoomRatio"] as? Number)?.toDouble() ?: 1.0) >= 1.8)
            }
            if (!hasExposedStandaloneBackUw || !hasExposedStandaloneBackTele) {
                for (id in openableIds) {
                    try {
                        val c = cameraManager.getCameraCharacteristics(id)
                        if (c.get(CameraCharacteristics.LENS_FACING) != CameraCharacteristics.LENS_FACING_BACK) continue
                        val zoomRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                            c.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                        } else null
                        val minZ = zoomRange?.lower ?: 1.0f
                        val maxZ = zoomRange?.upper ?: (c.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1.0f)
                        val map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: continue
                        val jpgPx = map.getOutputSizes(ImageFormat.JPEG)?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 12_000_000L
                        val caps = c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                        val isLogical = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                            caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)
                        var addedAny = false
                        if (!hasExposedStandaloneBackUw && minZ <= 0.82f) {
                            val uwZoom = max(0.5f, minZ)
                            out.add(
                                mapOf(
                                    "candidateId" to "${id}@zoom_uw",
                                    "openCameraId" to id,
                                    "physicalCameraId" to null,
                                    "zoomRatioOverride" to uwZoom.toDouble(),
                                    "focal35mm" to (baseFocal * uwZoom.toDouble()),
                                    "zoomRatio" to uwZoom.toDouble(),
                                    "maxPixels" to jpgPx,
                                    "supportsRaw" to false,
                                    "isLogical" to isLogical,
                                    "isPhysicalSub" to false,
                                    "isHiddenId" to false,
                                    "isZoomFallback" to true,
                                    "facing" to "back",
                                    "label" to formatZoomLabel(uwZoom.toDouble()),
                                )
                            )
                            addedAny = true
                        }
                        if (!hasExposedStandaloneBackTele && maxZ >= 2.0f) {
                            val teleZoom = if (maxZ >= 3.0f) 3.0f else 2.0f
                            out.add(
                                mapOf(
                                    "candidateId" to "${id}@zoom_tele",
                                    "openCameraId" to id,
                                    "physicalCameraId" to null,
                                    "zoomRatioOverride" to teleZoom.toDouble(),
                                    "focal35mm" to (baseFocal * teleZoom.toDouble()),
                                    "zoomRatio" to teleZoom.toDouble(),
                                    "maxPixels" to jpgPx,
                                    "supportsRaw" to false,
                                    "isLogical" to isLogical,
                                    "isPhysicalSub" to false,
                                    "isHiddenId" to false,
                                    "isZoomFallback" to true,
                                    "facing" to "back",
                                    "label" to formatZoomLabel(teleZoom.toDouble()),
                                )
                            )
                            addedAny = true
                        }
                        if (addedAny) break
                    } catch (_: Exception) {}
                }
            }
        } catch (_: Exception) {}
        return out
    }

    @SuppressLint("MissingPermission")
    fun testOpenCandidate(spec: Map<String, Any?>, result: MethodChannel.Result) {
        if (ContextCompat.checkSelfPermission(activity, Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            result.success(mapOf("ok" to false, "error" to "Camera permission not granted"))
            return
        }
        val initialTextureEntry = ensureValidTextureEntryOnUi()
        val gen = openGeneration.incrementAndGet()
        ensureCameraThread()
        val handler = cameraHandler!!
        handler.post {
            val responded = AtomicBoolean(false)
            val openStageRef = AtomicReference("prepare")
            var activeTex = initialTextureEntry
            var textureRecreatedForCall = false
            fun finishFail(msg: String) {
                if (responded.compareAndSet(false, true)) {
                    if (openGeneration.get() == gen) {
                        closeCameraInternal(releaseTexture = false)
                    }
                    activity.runOnUiThread {
                        result.success(
                            mapOf(
                                "ok" to false,
                                "error" to msg,
                                "stage" to openStageRef.get(),
                                "textureId" to activeTex.id(),
                                "textureRecreated" to textureRecreatedForCall,
                            )
                        )
                    }
                }
            }
            if (openGeneration.get() != gen) {
                finishFail("Superseded by newer camera request")
                return@post
            }
            val watchdog = Runnable {
                finishFail("Timeout opening candidate (stage=${openStageRef.get()}, tex=${activeTex.id()})")
            }
            handler.postDelayed(watchdog, 4500L)

            fun runOpenAttempt(texEntry: TextureRegistry.SurfaceTextureEntry, allowSurfaceRetry: Boolean) {
                activeTex = texEntry
                openStageRef.set("prepare")
                try {
                    val hadActiveDevice = closeCameraInternal(releaseTexture = false)
                    if (hadActiveDevice) {
                        val cooldown = platformPolicy.closeCooldownMs.coerceIn(120L, 450L)
                        try { Thread.sleep(cooldown) } catch (_: InterruptedException) {}
                    }
                    val rawOpenCamId = (spec["openCameraId"] ?: spec["cameraId"])?.toString()?.takeIf { it.isNotBlank() }
                        ?: return finishFail("Missing openCameraId")
                    val rawPhysId = (spec["physicalCameraId"] ?: spec["physicalId"])?.toString()?.takeIf { it.isNotBlank() }
                    val (openCamId, physId) = normalizeCameraAndPhysicalId(rawOpenCamId, rawPhysId)
                    val wantRaw = (spec["supportsRaw"] as? Boolean) ?: (spec["preferRaw"] as? Boolean) ?: false
                    val label = spec["label"]?.toString() ?: "1x"
                    val candId = spec["candidateId"]?.toString() ?: openCamId
                    val focal35 = (spec["focal35mm"] as? Number)?.toDouble() ?: 24.0
                    val ratio = (spec["zoomRatio"] as? Number)?.toDouble() ?: 1.0
                    val zoomOv = (spec["zoomRatioOverride"] as? Number)?.toFloat()
                        ?: if (ratio < 0.95 || (physId != null && ratio > 1.05)) ratio.toFloat() else null

                    val chars = cameraManager.getCameraCharacteristics(openCamId)
                    val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                        ?: return finishFail("Missing stream map")
                    val bindPhysRaw = wantRaw && physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
                    val physChars = if (bindPhysRaw) {
                        try { cameraManager.getCameraCharacteristics(physId!!) } catch (_: Exception) { null }
                    } else null

                    activeLensId = candId
                    activeOpenCameraId = openCamId
                    activeSupportsRaw = wantRaw
                    activeChars = chars
                    activeStillChars = physChars ?: chars
                    activePhysicalCameraId = if (physChars != null) physId else null
                    activeZoomRatio = zoomOv
                    activeWbGainR = ((spec["wbGainR"] as? Number)?.toDouble() ?: 1.0).coerceIn(0.75, 1.35)
                    activeWbGainB = ((spec["wbGainB"] as? Number)?.toDouble() ?: 1.0).coerceIn(0.75, 1.35)
                    val stillOis = (physChars ?: chars).get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                    activeOisSupported = (spec["oisSupported"] as? Boolean)
                        ?: (stillOis?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true)
                    activeHalMaxExpMs = ((spec["halMaxExpMs"] as? Number)?.toDouble() ?: 0.0).coerceIn(0.0, 2000.0)
                    activeFocal35mm = ((spec["focal35mm"] as? Number)?.toDouble() ?: 24.0).coerceIn(10.0, 300.0)
                    activeOrientationFix = spec["orientationFix"]?.toString()?.takeIf {
                        it == "auto" || it == "flipV" || it == "rotate180" || it == "flipH"
                    } ?: "auto"
                    sensorOrientation = (physChars ?: chars).get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
                    activeLensFacing = chars.get(CameraCharacteristics.LENS_FACING) ?: CameraCharacteristics.LENS_FACING_BACK
                    lastAeHasTelemetry = false
                    lastAePostRawBoost = 100
                    warmUpLocationAsync()

                    val previewSizes = map.getOutputSizes(SurfaceTexture::class.java)
                        ?: return finishFail("No preview sizes")
                    previewSize = chooseBest4by3PreviewSize(previewSizes)
                    val st = texEntry.surfaceTexture()
                    st.setDefaultBufferSize(previewSize.width, previewSize.height)
                    previewSurface?.release()
                    previewSurface = Surface(st)

                    closeStillReaderSafely(stillReader)
                    if (wantRaw) {
                        val stillCharsForRaw = physChars ?: chars
                        val stillMap = stillCharsForRaw.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: map
                        val rawSizes = stillMap.getOutputSizes(ImageFormat.RAW_SENSOR)
                            ?: return finishFail("No RAW sizes")
                        val rawActiveArr = stillCharsForRaw.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
                            ?: stillCharsForRaw.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                        val bestRaw = chooseHardwareBinnedStillSize(rawSizes, rawActiveArr, preferActiveMatch = true)
                        stillReader = try {
                            ImageReader.newInstance(bestRaw.width, bestRaw.height, ImageFormat.RAW_SENSOR, 4)
                        } catch (_: Throwable) {
                            ImageReader.newInstance(bestRaw.width, bestRaw.height, ImageFormat.RAW_SENSOR, 3)
                        }
                    } else {
                        val jpegSizes = map.getOutputSizes(ImageFormat.JPEG)
                            ?: return finishFail("No JPEG sizes")
                        val bestJpeg = chooseHardwareBinnedStillSize(jpegSizes)
                        stillReader = ImageReader.newInstance(bestJpeg.width, bestJpeg.height, ImageFormat.JPEG, 4)
                    }
                    zslFallbackDisabled = false
                    onDemandCaptureWaiting.set(false)
                    clearZslRing()
                    stillReader!!.setOnImageAvailableListener({ r -> handleStillReaderImage(r) }, subPreviewHandler ?: handler)

                    subPreviewReader?.close()
                    val yuvSizes = map.getOutputSizes(ImageFormat.YUV_420_888) ?: arrayOf(Size(320, 240))
                    val subSize = chooseSubPreviewSize(yuvSizes)
                    subPreviewReader = ImageReader.newInstance(subSize.width, subSize.height, ImageFormat.YUV_420_888, 3)
                    subPreviewReader!!.setOnImageAvailableListener({ r ->
                        val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                        try {
                            handleSubPreviewImage(img)
                        } catch (_: Throwable) {
                        } finally {
                            try { img.close() } catch (_: Exception) {}
                        }
                    }, handler)

                    openStageRef.set("waiting_onOpened")
                    cameraManager.openCamera(openCamId, object : CameraDevice.StateCallback() {
                        override fun onOpened(device: CameraDevice) {
                            if (openGeneration.get() != gen) {
                                handler.removeCallbacks(watchdog)
                                try { device.close() } catch (_: Exception) {}
                                finishFail("Superseded by newer camera request")
                                return
                            }
                            cameraDevice = device
                            openStageRef.set("waiting_onConfigured")
                            createPreviewSession { ok, err ->
                                if (openGeneration.get() != gen) {
                                    handler.removeCallbacks(watchdog)
                                    if (cameraDevice === device) {
                                        try { captureSession?.close() } catch (_: Exception) {}
                                        captureSession = null
                                        try { device.close() } catch (_: Exception) {}
                                        cameraDevice = null
                                    }
                                    finishFail("Superseded by newer camera request")
                                    return@createPreviewSession
                                }
                                if (ok) {
                                    handler.removeCallbacks(watchdog)
                                    if (responded.compareAndSet(false, true)) {
                                        val lens = LensInfo(candId, label, ratio, wantRaw, focal35)
                                        val info = buildCameraInfoMap(chars, lens).toMutableMap()
                                        info["ok"] = true
                                        info["textureRecreated"] = textureRecreatedForCall
                                        activity.runOnUiThread { result.success(info) }
                                    }
                                } else if (allowSurfaceRetry && isSurfaceLikelyBad(err) && !responded.get()) {
                                    textureRecreatedForCall = true
                                    val freshTex = recreateTextureEntryOnUiSync("testOpen:${err ?: "session_failed"}")
                                    handler.post { runOpenAttempt(freshTex, false) }
                                } else {
                                    handler.removeCallbacks(watchdog)
                                    finishFail(err ?: "Session failed")
                                }
                            }
                        }
                        override fun onDisconnected(device: CameraDevice) {
                            handler.removeCallbacks(watchdog)
                            try { device.close() } catch (_: Exception) {}
                            if (cameraDevice === device) { cameraDevice = null; captureSession = null }
                            finishFail("Disconnected (stage=${openStageRef.get()})")
                        }
                        override fun onError(device: CameraDevice, error: Int) {
                            handler.removeCallbacks(watchdog)
                            try { device.close() } catch (_: Exception) {}
                            if (cameraDevice === device) { cameraDevice = null; captureSession = null }
                            finishFail("Camera error $error (stage=${openStageRef.get()})")
                        }
                    }, handler)
                } catch (e: Throwable) {
                    val errMsg = e.message ?: e.toString()
                    if (allowSurfaceRetry && isSurfaceLikelyBad(errMsg) && !responded.get()) {
                        textureRecreatedForCall = true
                        val freshTex = recreateTextureEntryOnUiSync("testOpenCatch:$errMsg")
                        handler.post { runOpenAttempt(freshTex, false) }
                    } else {
                        handler.removeCallbacks(watchdog)
                        finishFail("$errMsg (stage=${openStageRef.get()})")
                    }
                }
            }

            runOpenAttempt(initialTextureEntry, allowSurfaceRetry = true)
        }
    }

    fun discoverBackLenses(ignoreCustomOverrides: Boolean = false): List<LensInfo> {
        if (!ignoreCustomOverrides) {
            val custom = customLensOverrides
            if (!custom.isNullOrEmpty()) return custom
        }
        val rawCandidates = mutableListOf<LensInfo>()
        try {
            val openableIds = cameraManager.cameraIdList
            val parsed = mutableListOf<LensCandidate>()
            data class LogicalParentInfo(
                val id: String,
                val chars: CameraCharacteristics,
                val supportsRaw: Boolean,
                val hwScore: Int,
                val baseFocal35: Double,
                val minZoom: Float,
                val maxZoom: Float,
            )
            val logicalParents = mutableListOf<LogicalParentInfo>()

            val frontParsed = mutableListOf<LensCandidate>()

            // Pass 1: Standalone openable back & front cameras in cameraManager.cameraIdList
            for (id in openableIds) {
                if (failedLensIds.contains(id)) continue
                try {
                    val c = cameraManager.getCameraCharacteristics(id)
                    val lensFacing = c.get(CameraCharacteristics.LENS_FACING)
                    if (lensFacing != CameraCharacteristics.LENS_FACING_BACK &&
                        lensFacing != CameraCharacteristics.LENS_FACING_FRONT
                    ) {
                        continue
                    }
                    val isFrontCam = (lensFacing == CameraCharacteristics.LENS_FACING_FRONT)
                    val caps = c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                    if (!caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE)) {
                        continue
                    }
                    val map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: continue
                    val prevSizes = map.getOutputSizes(SurfaceTexture::class.java)
                    val yuvSizes = map.getOutputSizes(ImageFormat.YUV_420_888)
                    val jpegSizes = map.getOutputSizes(ImageFormat.JPEG)
                    if (prevSizes.isNullOrEmpty() || yuvSizes.isNullOrEmpty() || jpegSizes.isNullOrEmpty()) {
                        continue
                    }
                    val rawSizes = map.getOutputSizes(ImageFormat.RAW_SENSOR)
                    val hasRaw = !failedRawLensIds.contains(id) &&
                        caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) &&
                        !rawSizes.isNullOrEmpty()

                    val maxRawPx = rawSizes?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                    val maxJpegPx = jpegSizes.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                    val maxPx = if (hasRaw && maxRawPx > 0L) maxRawPx else maxJpegPx
                    // Skip tiny auxiliary depth/bokeh sensors (< 2MP)
                    if (maxPx < 2_000_000L) continue

                    val focals = c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    val phys = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    if (focals == null || focals.isEmpty() || phys == null || phys.width <= 0f) {
                        continue
                    }
                    val focal35 = (focals[0].toDouble() / phys.width.toDouble()) * 36.0
                    if (focal35 < 8.0 || focal35 > 400.0) continue

                    val hwLevel = c.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)
                        ?: CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY
                    val hwScore = when (hwLevel) {
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_3 -> 400
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_FULL -> 300
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED -> 150
                        else -> 50
                    }
                    val isLogicalMulti = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)
                    } else {
                        false
                    }
                    val mpScore = ((maxPx / 1_000_000L).coerceAtMost(100L)).toInt()
                    val score = (if (hasRaw) 10_000 else 0) +
                        hwScore +
                        (if (!isLogicalMulti) 120 else 0) +
                        mpScore

                    val candObj = LensCandidate(
                        id = id,
                        openCameraId = id,
                        supportsRaw = hasRaw,
                        focal35mm = focal35,
                        maxPixels = maxPx,
                        score = score,
                        zoomRatioOverride = null,
                        facing = if (isFrontCam) "front" else "back",
                    )
                    if (isFrontCam) {
                        frontParsed.add(candObj)
                        continue
                    }
                    parsed.add(candObj)

                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        val zoomRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                            c.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                        } else {
                            null
                        }
                        val minZ = zoomRange?.lower ?: 1.0f
                        val maxZ = zoomRange?.upper
                            ?: (c.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1.0f)
                        if (isLogicalMulti || minZ <= 0.72f || maxZ >= 2.0f) {
                            logicalParents.add(
                                LogicalParentInfo(
                                    id = id,
                                    chars = c,
                                    supportsRaw = hasRaw,
                                    hwScore = hwScore,
                                    baseFocal35 = focal35,
                                    minZoom = minZ,
                                    maxZoom = maxZ,
                                )
                            )
                        }
                    }
                } catch (_: Exception) {
                }
            }

            // Round 176 (v1.3.2): When camera lenses have NOT been calibrated yet, keep a minimal
            // single main back camera (1x) and do NOT expose legacy physical/virtual zoom presets
            // or uncalibrated front cameras that can trigger OEM HAL bugs. Full multi-lens support
            // activates once the user completes lens calibration (which uses listAllCameraCandidates).
            if (!ignoreCustomOverrides && customLensOverrides.isNullOrEmpty()) {
                if (parsed.isEmpty()) return emptyList()
                val mainCandidates = parsed
                    .filter { it.focal35mm in 20.0..32.0 }
                    .sortedWith(compareByDescending<LensCandidate> { it.score }.thenBy { abs(it.focal35mm - 24.0) })
                val mainRef = mainCandidates.firstOrNull()
                    ?: parsed.minByOrNull { abs(it.focal35mm - 24.0) }!!
                val fallbackChain = if (mainCandidates.isNotEmpty()) mainCandidates else listOf(mainRef)
                return listOf(
                    LensInfo(
                        id = mainRef.id,
                        label = "1x",
                        zoomRatio = 1.0,
                        supportsRaw = mainRef.supportsRaw,
                        focal35mm = mainRef.focal35mm,
                        candidates = fallbackChain,
                        facing = "back",
                    )
                )
            }

            // Pass 2 (API 28+): Inspect physicalCameraIds under each logical multi-camera.
            // Route them safely via openCameraId = logicalParent.id + CONTROL_ZOOM_RATIO / SCALER_CROP_REGION
            // so telephoto / ultrawide lenses hidden behind logical cameras work without crashing HALs.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                for (parent in logicalParents) {
                    val physIds = try {
                        parent.chars.physicalCameraIds
                    } catch (_: Exception) {
                        emptySet()
                    }
                    if (physIds.isEmpty()) continue

                    data class PhysMetrics(val physId: String, val focal35: Double, val maxPx: Long, val supportsRaw: Boolean)
                    val physList = mutableListOf<PhysMetrics>()
                    for (pid in physIds) {
                        try {
                            val pc = cameraManager.getCameraCharacteristics(pid)
                            if (pc.get(CameraCharacteristics.LENS_FACING) != CameraCharacteristics.LENS_FACING_BACK) {
                                continue
                            }
                            val pFocals = pc.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                            val pPhys = pc.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                            if (pFocals == null || pFocals.isEmpty() || pPhys == null || pPhys.width <= 0f) {
                                continue
                            }
                            val pFocal35 = (pFocals[0].toDouble() / pPhys.width.toDouble()) * 36.0
                            if (pFocal35 < 8.0 || pFocal35 > 400.0) continue

                            val pMap = pc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                            val pRawPx = pMap?.getOutputSizes(ImageFormat.RAW_SENSOR)
                                ?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                            val pJpegPx = pMap?.getOutputSizes(ImageFormat.JPEG)
                                ?.maxOfOrNull { it.width.toLong() * it.height.toLong() } ?: 0L
                            val pArr = pc.get(CameraCharacteristics.SENSOR_INFO_PIXEL_ARRAY_SIZE)
                            val pArrPx = if (pArr != null) pArr.width.toLong() * pArr.height.toLong() else 0L
                            val pCaps = pc.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                            val pHasRaw = pCaps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) && pRawPx > 0L
                            val pMaxPx = max(max(pRawPx, pJpegPx), pArrPx)
                            if (pMaxPx < 2_000_000L) continue

                            physList.add(PhysMetrics(pid, pFocal35, pMaxPx, pHasRaw))
                        } catch (_: Exception) {
                        }
                    }
                    if (physList.isEmpty()) continue

                    val logicalMainFocal = physList
                        .filter { it.focal35 in 20.0..32.0 }
                        .minByOrNull { abs(it.focal35 - 24.0) }?.focal35
                        ?: parent.baseFocal35.coerceAtLeast(12.0)

                    for (pm in physList) {
                        val rawZoom = (pm.focal35 / logicalMainFocal).toFloat()
                        // For ultrawide (< 0.85x), require the logical parent to actually support < 0.85x zoom
                        // so HALs with minZoom == 1.0f never clamp 0.6x up to 1.0x.
                        if (rawZoom < 0.85f && parent.minZoom > 0.85f) continue
                        if (rawZoom < parent.minZoom - 0.15f || rawZoom > parent.maxZoom + 0.5f) continue
                        val clampedZoom = rawZoom.coerceIn(parent.minZoom, parent.maxZoom)
                        // Skip 1x duplicate if parent itself is already in parsed at ~1x
                        if (abs(clampedZoom - 1.0f) < 0.12f) continue
                        val candId = "${parent.id}@phys_${pm.physId}"
                        if (failedLensIds.contains(candId)) continue
                        val mpScore = ((pm.maxPx / 1_000_000L).coerceAtMost(100L)).toInt()
                        // For telephoto (> 1x), bind RAW to the physical sensor when supported.
                        // For logical-routed ultrawide (< 0.85x), avoid attaching RAW_SENSOR to the logical
                        // session because many OEM HALs clamp CONTROL_ZOOM_RATIO to >= 1.0x when RAW is active;
                        // standalone openable ultrawide IDs from Pass 1 still get full RAW support + priority.
                        val candHasRaw = rawZoom >= 0.85f &&
                            parent.supportsRaw &&
                            pm.supportsRaw &&
                            !failedRawLensIds.contains(candId)
                        val score = (if (candHasRaw) 10_000 else 0) + parent.hwScore + 40 + mpScore
                        parsed.add(
                            LensCandidate(
                                id = candId,
                                openCameraId = parent.id,
                                supportsRaw = candHasRaw,
                                focal35mm = pm.focal35,
                                maxPixels = pm.maxPx,
                                score = score,
                                zoomRatioOverride = clampedZoom,
                                physicalCameraId = pm.physId,
                            )
                        )
                    }
                }
            }

            if (parsed.isEmpty()) return emptyList()

            // Find main wide reference (~20-32mm eq, prefer highest score)
            val mainRef = parsed
                .filter { it.focal35mm in 20.0..32.0 }
                .sortedWith(compareByDescending<LensCandidate> { it.score }.thenBy { abs(it.focal35mm - 24.0) })
                .firstOrNull()
                ?: parsed.minByOrNull { abs(it.focal35mm - 24.0) }!!
            val baseFocal = mainRef.focal35mm.coerceAtLeast(12.0)

            // Pass 3: OEM HAL fallback when a logical multi-camera hides physicalCameraIds completely.
            // If CONTROL_ZOOM_RATIO_RANGE spans ultrawide (<= 0.72x) or telephoto (>= 3.0x) and no
            // matching bucket exists yet, expose logical-zoom presets so telephoto/ultrawide stay usable.
            val bestLogical = logicalParents
                .sortedWith(compareByDescending<LogicalParentInfo> { it.supportsRaw }.thenByDescending { it.hwScore })
                .firstOrNull()
            if (bestLogical != null) {
                val hasUw = parsed.any { (it.focal35mm / baseFocal) < 0.85 }
                if (!hasUw && bestLogical.minZoom <= 0.72f) {
                    val uwZoom = max(0.5f, bestLogical.minZoom)
                    val uwId = "${bestLogical.id}@zoom_uw"
                    if (!failedLensIds.contains(uwId)) {
                        // Synthetic logical zoom without known physicalCameraId uses zoomed JPEG
                        // so the HAL actually captures the requested ultrawide focal length rather than 1x RAW.
                        parsed.add(
                            LensCandidate(
                                id = uwId,
                                openCameraId = bestLogical.id,
                                supportsRaw = false,
                                focal35mm = baseFocal * uwZoom.toDouble(),
                                maxPixels = 12_000_000L,
                                score = bestLogical.hwScore + 20,
                                zoomRatioOverride = uwZoom,
                                physicalCameraId = null,
                            )
                        )
                    }
                }
                val hasTele = parsed.any { (it.focal35mm / baseFocal) >= 1.8 }
                if (!hasTele && bestLogical.maxZoom >= 2.0f) {
                    val teleZoom = if (bestLogical.maxZoom >= 3.0f) 3.0f else 2.0f
                    val teleId = "${bestLogical.id}@zoom_tele"
                    if (!failedLensIds.contains(teleId)) {
                        // Synthetic logical zoom without known physicalCameraId uses zoomed JPEG
                        // so the HAL actually captures the 3x telephoto rather than 1x main RAW.
                        parsed.add(
                            LensCandidate(
                                id = teleId,
                                openCameraId = bestLogical.id,
                                supportsRaw = false,
                                focal35mm = baseFocal * teleZoom.toDouble(),
                                maxPixels = 12_000_000L,
                                score = bestLogical.hwScore + 20,
                                zoomRatioOverride = teleZoom,
                                physicalCameraId = null,
                            )
                        )
                    }
                }
            }

            // Strongly prefer standalone openable ultrawide IDs (zoomRatioOverride == null)
            // over logical-routed 0@phys_uw / 0@zoom_uw so 0.6x always uses the real ultrawide lens.
            val boosted = parsed.map { cand ->
                val ratio = cand.focal35mm / baseFocal
                if (cand.zoomRatioOverride == null && ratio < 0.85) {
                    cand.copy(score = cand.score + 20_000)
                } else {
                    cand
                }
            }

            // Group into focal-length buckets (~16% tolerance), keeping all ranked candidates per bucket
            data class MutableBucket(
                var ratio: Double,
                val members: MutableList<LensCandidate>,
            )
            val buckets = mutableListOf<MutableBucket>()
            for (cand in boosted.sortedByDescending { it.score }) {
                val ratio = (cand.focal35mm / baseFocal).coerceIn(0.4, 15.0)
                val existing = buckets.firstOrNull { abs(it.ratio - ratio) / max(ratio, 0.5) < 0.16 }
                if (existing != null) {
                    existing.members.add(cand)
                } else {
                    buckets.add(MutableBucket(ratio, mutableListOf(cand)))
                }
            }

            val grouped = buckets.map { b ->
                val ranked = b.members.sortedByDescending { it.score }
                val best = ranked.first()
                LensInfo(
                    id = best.id,
                    label = formatZoomLabel(b.ratio),
                    zoomRatio = b.ratio,
                    supportsRaw = best.supportsRaw,
                    focal35mm = best.focal35mm,
                    candidates = ranked,
                )
            }.sortedBy { it.zoomRatio }

            rawCandidates.addAll(grouped)
            if (frontParsed.isNotEmpty()) {
                val rankedFront = frontParsed.sortedByDescending { it.score }
                val bestFront = rankedFront.first()
                rawCandidates.add(
                    LensInfo(
                        id = bestFront.id,
                        label = "前置",
                        zoomRatio = 1.0,
                        supportsRaw = bestFront.supportsRaw,
                        focal35mm = bestFront.focal35mm,
                        candidates = rankedFront,
                        facing = "front",
                    )
                )
            }
        } catch (_: Exception) {
        }
        return rawCandidates
    }

    private fun formatZoomLabel(ratio: Double): String {
        return when {
            ratio < 0.85 -> String.format(Locale.US, "%.1fx", (ratio * 10.0).roundToInt() / 10.0)
            ratio < 1.35 -> "1x"
            ratio < 10.0 -> {
                val rounded = (ratio * 10.0).roundToInt() / 10.0
                if (abs(rounded - rounded.roundToInt()) < 0.12) {
                    "${rounded.roundToInt()}x"
                } else {
                    String.format(Locale.US, "%.1fx", rounded)
                }
            }
            else -> "${ratio.roundToInt()}x"
        }
    }

    private fun startOrientationListenerOnUi() {
        val mgr = sensorManager ?: return
        val gravitySensor = mgr.getDefaultSensor(Sensor.TYPE_GRAVITY)
        val sensor = gravitySensor ?: mgr.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)
        if (sensor == null) {
            orientationSensorTypeName = "NONE"
            return
        }
        orientationSensorTypeName = if (gravitySensor != null) "GRAVITY" else "ACCELEROMETER"
        val useLowPass = (gravitySensor == null)
        orientationInitialized = false
        accelLowPassReady = false

        orientationSensorListener?.let {
            try { mgr.unregisterListener(it) } catch (_: Exception) {}
        }
        val listener = object : SensorEventListener {
            override fun onSensorChanged(event: SensorEvent) {
                val vals = event.values
                if (vals.size < 3) return
                val gx: Float
                val gy: Float
                val gz: Float
                if (useLowPass) {
                    if (!accelLowPassReady) {
                        accelLowPass[0] = vals[0]
                        accelLowPass[1] = vals[1]
                        accelLowPass[2] = vals[2]
                        accelLowPassReady = true
                    } else {
                        val alpha = 0.25f
                        accelLowPass[0] += alpha * (vals[0] - accelLowPass[0])
                        accelLowPass[1] += alpha * (vals[1] - accelLowPass[1])
                        accelLowPass[2] += alpha * (vals[2] - accelLowPass[2])
                    }
                    gx = accelLowPass[0]
                    gy = accelLowPass[1]
                    gz = accelLowPass[2]
                } else {
                    gx = vals[0]
                    gy = vals[1]
                    gz = vals[2]
                }
                lastGravityX = gx
                lastGravityY = gy
                lastGravityZ = gz

                val nowMs = System.currentTimeMillis()
                if (nowMs - lastGravityEmitMs >= 22L) {
                    lastGravityEmitMs = nowMs
                    val emitGx = gx.toDouble()
                    val emitGy = gy.toDouble()
                    val emitGz = gz.toDouble()
                    activity.runOnUiThread {
                        try {
                            channel.invokeMethod(
                                "onGravityChanged",
                                mapOf("gx" to emitGx, "gy" to emitGy, "gz" to emitGz),
                            )
                        } catch (_: Exception) {}
                    }
                }

                // Ignore only when device is nearly flat on a horizontal surface (~within 12 deg)
                val xyMag = hypot(gx.toDouble(), gy.toDouble())
                if (xyMag < 2.0) return

                // Exact Android clockwise physical orientation convention:
                // 0 = upright portrait, 90 = right edge down, 180 = reverse portrait, 270 = left edge down
                val x = -gx.toDouble()
                val y = -gy.toDouble()
                var deg = 90 - Math.toDegrees(atan2(-y, x)).roundToInt()
                while (deg >= 360) deg -= 360
                while (deg < 0) deg += 360
                lastRawOrientationDeg = deg

                val next = if (!orientationInitialized) {
                    orientationInitialized = true
                    ((deg + 45) / 90 * 90) % 360
                } else {
                    when {
                        deg >= 325 || deg <= 35 -> 0
                        deg in 55..125 -> 90
                        deg in 145..215 -> 180
                        deg in 235..305 -> 270
                        else -> deviceRotationDeg
                    }
                }
                if (next != deviceRotationDeg) {
                    deviceRotationDeg = next
                    activity.runOnUiThread {
                        try {
                            channel.invokeMethod("onOrientationChanged", mapOf("degrees" to next))
                        } catch (_: Exception) {}
                    }
                }
            }

            override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
        }
        orientationSensorListener = listener
        lastGravityEmitMs = 0L
        try {
            mgr.registerListener(listener, sensor, SensorManager.SENSOR_DELAY_GAME)
        } catch (_: Exception) {}
        startTapMotionListenerOnUi()
    }

    private fun stopOrientationListenerOnUi() {
        try {
            orientationSensorListener?.let { sensorManager?.unregisterListener(it) }
        } catch (_: Exception) {}
        stopTapMotionListenerOnUi()
    }

    private fun resetTapMotionUnlockState(armDelayMs: Long = 320L) {
        tapMotionBaselineReady = false
        tapMotionArmedMs = System.currentTimeMillis() + armDelayMs
        tapMotionShakeAccumMs = 0L
        tapMotionLastLinearMs = 0L
        tapMotionLastGyroNs = 0L
        tapMotionGyroAccumRad = 0.0
        tapAccelGravityReady = false
        tapMotionUnlockedDispatched.set(false)
    }

    private fun triggerTapMotionUnlockFromSensor() {
        if (lockMode != AfAeLockMode.TAP_TEMPORARY || capturingNow.get() || flashPrepState != FlashPrepState.OFF) {
            return
        }
        if (!tapMotionUnlockedDispatched.compareAndSet(false, true)) return
        cameraHandler?.post {
            if (lockMode != AfAeLockMode.TAP_TEMPORARY || capturingNow.get() || flashPrepState != FlashPrepState.OFF) {
                tapMotionUnlockedDispatched.set(false)
                return@post
            }
            unlockAfAeLocked()
            activity.runOnUiThread {
                try {
                    channel.invokeMethod("onAfAeUnlocked", null)
                } catch (_: Exception) {}
            }
        }
    }

    private fun startTapMotionListenerOnUi() {
        val mgr = sensorManager ?: return
        stopTapMotionListenerOnUi()
        val rotSensor = mgr.getDefaultSensor(Sensor.TYPE_GAME_ROTATION_VECTOR)
            ?: mgr.getDefaultSensor(Sensor.TYPE_ROTATION_VECTOR)
        val gyroSensor = if (rotSensor == null) mgr.getDefaultSensor(Sensor.TYPE_GYROSCOPE) else null
        val linearSensor = mgr.getDefaultSensor(Sensor.TYPE_LINEAR_ACCELERATION)
        val fallbackAccel = if (linearSensor == null) mgr.getDefaultSensor(Sensor.TYPE_ACCELEROMETER) else null
        tapMotionHasRotationSensor = (rotSensor != null || gyroSensor != null)
        tapMotionHasLinearSensor = (linearSensor != null || fallbackAccel != null)
        if (!tapMotionHasRotationSensor && !tapMotionHasLinearSensor) return

        val listener = object : SensorEventListener {
            override fun onSensorChanged(event: SensorEvent) {
                // Only single-tap temporary lock responds to shake/turn; PERMANENT long-press lock ignores IMU.
                if (lockMode != AfAeLockMode.TAP_TEMPORARY || capturingNow.get() || flashPrepState != FlashPrepState.OFF) {
                    return
                }
                val nowMs = System.currentTimeMillis()
                if (nowMs < tapMotionArmedMs) {
                    return
                }
                val vals = event.values
                when (event.sensor.type) {
                    Sensor.TYPE_GAME_ROTATION_VECTOR,
                    Sensor.TYPE_ROTATION_VECTOR -> {
                        if (vals.size < 3) return
                        val q = FloatArray(4)
                        SensorManager.getQuaternionFromVector(q, vals)
                        val qNorm = sqrt((q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).toDouble()).toFloat()
                        if (qNorm <= 1e-4f) return
                        q[0] /= qNorm; q[1] /= qNorm; q[2] /= qNorm; q[3] /= qNorm
                        if (!tapMotionBaselineReady) {
                            tapBaseQuat[0] = q[0]
                            tapBaseQuat[1] = q[1]
                            tapBaseQuat[2] = q[2]
                            tapBaseQuat[3] = q[3]
                            tapMotionBaselineReady = true
                            return
                        }
                        val dot = abs(
                            (q[0] * tapBaseQuat[0] +
                                q[1] * tapBaseQuat[1] +
                                q[2] * tapBaseQuat[2] +
                                q[3] * tapBaseQuat[3]).toDouble()
                        ).coerceIn(0.0, 1.0)
                        val angleDeg = Math.toDegrees(2.0 * acos(dot))
                        if (angleDeg >= 16.0) {
                            triggerTapMotionUnlockFromSensor()
                        }
                    }
                    Sensor.TYPE_GYROSCOPE -> {
                        if (vals.size < 3) return
                        val ts = event.timestamp
                        if (tapMotionLastGyroNs == 0L) {
                            tapMotionLastGyroNs = ts
                            return
                        }
                        val dtSec = ((ts - tapMotionLastGyroNs).coerceIn(0L, 200_000_000L)) / 1_000_000_000.0
                        tapMotionLastGyroNs = ts
                        val omega = sqrt((vals[0] * vals[0] + vals[1] * vals[1] + vals[2] * vals[2]).toDouble())
                        if (omega > 0.12) {
                            tapMotionGyroAccumRad += omega * dtSec
                        }
                        if (Math.toDegrees(tapMotionGyroAccumRad) >= 16.0 || omega >= 2.2) {
                            triggerTapMotionUnlockFromSensor()
                        }
                    }
                    Sensor.TYPE_LINEAR_ACCELERATION -> {
                        if (vals.size < 3) return
                        val linMag = sqrt((vals[0] * vals[0] + vals[1] * vals[1] + vals[2] * vals[2]).toDouble())
                        val dtMs = if (tapMotionLastLinearMs > 0L) (nowMs - tapMotionLastLinearMs).coerceIn(0L, 120L) else 20L
                        tapMotionLastLinearMs = nowMs
                        if (linMag >= 4.2) {
                            triggerTapMotionUnlockFromSensor()
                        } else if (linMag >= 2.0) {
                            tapMotionShakeAccumMs += dtMs
                            if (tapMotionShakeAccumMs >= 160L) {
                                triggerTapMotionUnlockFromSensor()
                            }
                        } else {
                            tapMotionShakeAccumMs = max(0L, tapMotionShakeAccumMs - dtMs)
                        }
                    }
                    Sensor.TYPE_ACCELEROMETER -> {
                        if (vals.size < 3) return
                        if (!tapAccelGravityReady) {
                            tapAccelGravity[0] = vals[0]
                            tapAccelGravity[1] = vals[1]
                            tapAccelGravity[2] = vals[2]
                            tapAccelGravityReady = true
                            tapMotionLastLinearMs = nowMs
                            return
                        }
                        val alpha = 0.82f
                        tapAccelGravity[0] = alpha * tapAccelGravity[0] + (1f - alpha) * vals[0]
                        tapAccelGravity[1] = alpha * tapAccelGravity[1] + (1f - alpha) * vals[1]
                        tapAccelGravity[2] = alpha * tapAccelGravity[2] + (1f - alpha) * vals[2]
                        val lx = vals[0] - tapAccelGravity[0]
                        val ly = vals[1] - tapAccelGravity[1]
                        val lz = vals[2] - tapAccelGravity[2]
                        val linMag = sqrt((lx * lx + ly * ly + lz * lz).toDouble())
                        val dtMs = if (tapMotionLastLinearMs > 0L) (nowMs - tapMotionLastLinearMs).coerceIn(0L, 120L) else 20L
                        tapMotionLastLinearMs = nowMs
                        if (linMag >= 4.5) {
                            triggerTapMotionUnlockFromSensor()
                        } else if (linMag >= 2.2) {
                            tapMotionShakeAccumMs += dtMs
                            if (tapMotionShakeAccumMs >= 180L) {
                                triggerTapMotionUnlockFromSensor()
                            }
                        } else {
                            tapMotionShakeAccumMs = max(0L, tapMotionShakeAccumMs - dtMs)
                        }
                    }
                }
            }

            override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
        }
        tapMotionSensorListener = listener
        try {
            rotSensor?.let { mgr.registerListener(listener, it, SensorManager.SENSOR_DELAY_GAME) }
            gyroSensor?.let { mgr.registerListener(listener, it, SensorManager.SENSOR_DELAY_GAME) }
            linearSensor?.let { mgr.registerListener(listener, it, SensorManager.SENSOR_DELAY_GAME) }
            fallbackAccel?.let { mgr.registerListener(listener, it, SensorManager.SENSOR_DELAY_GAME) }
        } catch (_: Exception) {}
    }

    private fun stopTapMotionListenerOnUi() {
        try {
            tapMotionSensorListener?.let { sensorManager?.unregisterListener(it) }
        } catch (_: Exception) {}
        tapMotionSensorListener = null
    }

    @SuppressLint("MissingPermission")
    fun openCamera(requestedLensId: String?, result: MethodChannel.Result) {
        if (ContextCompat.checkSelfPermission(activity, Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            result.error("NO_PERMISSION", "Camera permission not granted", null)
            return
        }
        // Flutter TextureRegistry.createSurfaceTexture() is @UiThread and MUST run on the main thread.
        val currentTextureEntry = ensureValidTextureEntryOnUi()
        val gen = openGeneration.incrementAndGet()
        previewFirstFrameEmittedGen = -1L
        startOrientationListenerOnUi()
        ensureCameraThread()
        val handler = cameraHandler!!
        handler.post {
            try {
                if (openGeneration.get() != gen) {
                    activity.runOnUiThread {
                        result.error("CANCELLED", "Camera open superseded", null)
                    }
                    return@post
                }
                closeCameraInternal(releaseTexture = false)
                if (requestedLensId == null) {
                    failedLensIds.clear()
                }
                // Round 205: Always reset manual shutter/ISO/EV/AF-AE state whenever opening or switching lenses.
                resetExposureAndAfStateForNewSession()
                availableLenses = discoverBackLenses()
                if (availableLenses.isEmpty() && (failedLensIds.isNotEmpty() || failedRawLensIds.isNotEmpty())) {
                    failedLensIds.clear()
                    failedRawLensIds.clear()
                    availableLenses = discoverBackLenses()
                }
                if (availableLenses.isEmpty()) {
                    activity.runOnUiThread {
                        result.error("NO_CAMERA", "No back-facing camera available", null)
                    }
                    return@post
                }
                val targetBucket = availableLenses.firstOrNull { bucket ->
                    bucket.id == requestedLensId || bucket.candidates.any { it.id == requestedLensId }
                }
                    ?: availableLenses.firstOrNull { it.facing == "back" && it.label == "1x" && it.supportsRaw }
                    ?: availableLenses.firstOrNull { it.facing == "back" && it.label == "1x" }
                    ?: availableLenses.firstOrNull { it.facing == "back" }
                    ?: availableLenses.first()

                // Build ordered attempt list: (candidate, useRaw, bucket)
                data class OpenAttempt(val candidate: LensCandidate, val useRaw: Boolean, val bucket: LensInfo)
                val attempts = mutableListOf<OpenAttempt>()
                val bucketCandidates = if (targetBucket.candidates.isNotEmpty()) {
                    targetBucket.candidates
                } else {
                    listOf(
                        LensCandidate(
                            id = targetBucket.id,
                            openCameraId = targetBucket.id,
                            supportsRaw = targetBucket.supportsRaw,
                            focal35mm = targetBucket.focal35mm,
                            maxPixels = 0L,
                            score = 0,
                            zoomRatioOverride = null,
                        )
                    )
                }
                for (cand in bucketCandidates) {
                    if (failedLensIds.contains(cand.id)) continue
                    if (cand.supportsRaw && !failedRawLensIds.contains(cand.id)) {
                        attempts.add(OpenAttempt(cand, true, targetBucket))
                    }
                    attempts.add(OpenAttempt(cand, false, targetBucket))
                }
                // Fallback to last known working lens if requested bucket fails completely
                val fallbackId = lastWorkingLensId
                if (fallbackId != null && attempts.none { it.candidate.id == fallbackId }) {
                    val fbBucket = availableLenses.firstOrNull { b -> b.id == fallbackId || b.candidates.any { it.id == fallbackId } }
                    val fbCand = fbBucket?.candidates?.firstOrNull { it.id == fallbackId } ?: fbBucket?.candidates?.firstOrNull()
                    if (fbBucket != null && fbCand != null) {
                        attempts.add(OpenAttempt(fbCand, fbCand.supportsRaw && !failedRawLensIds.contains(fbCand.id), fbBucket))
                    }
                }
                if (attempts.isEmpty()) {
                    activity.runOnUiThread {
                        result.error("NO_CAMERA", "No usable camera stream available", null)
                    }
                    return@post
                }

                var systemFallbackAppended = false
                fun tryAttempt(index: Int, lastError: String?) {
                    if (index >= attempts.size) {
                        if (!systemFallbackAppended && !customLensOverrides.isNullOrEmpty()) {
                            systemFallbackAppended = true
                            val sysLenses = discoverBackLenses(ignoreCustomOverrides = true)
                            val sysMain = sysLenses.firstOrNull { it.facing == "back" && it.label == "1x" }
                                ?: sysLenses.firstOrNull { it.facing == "back" }
                                ?: sysLenses.firstOrNull()
                            val sysCand = sysMain?.candidates?.firstOrNull()
                            if (sysMain != null && sysCand != null) {
                                lastOpenFallbackEvent = "CUSTOM_OVERRIDE_FALLBACK_TO_SYSTEM_MAIN(err=${lastError ?: "unknown"} -> id=${sysCand.openCameraId})"
                                android.util.Log.w("PhotonCameraController", lastOpenFallbackEvent!!)
                                if (sysCand.supportsRaw) {
                                    attempts.add(OpenAttempt(sysCand, true, sysMain))
                                }
                                attempts.add(OpenAttempt(sysCand, false, sysMain))
                                tryAttempt(index, lastError)
                                return
                            }
                        }
                        activity.runOnUiThread {
                            result.error("OPEN_ERROR", lastError ?: "Failed to open camera lens", null)
                        }
                        return
                    }
                    val attempt = attempts[index]
                    val cand = attempt.candidate
                    try {
                        val hadActiveInOpen = closeCameraInternal(releaseTexture = false)
                        if (hadActiveInOpen) {
                            val cooldown = platformPolicy.closeCooldownMs.coerceIn(120L, 450L)
                            try { Thread.sleep(cooldown) } catch (_: InterruptedException) {}
                        }
                        val chars = cameraManager.getCameraCharacteristics(cand.openCameraId)
                        val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                            ?: throw IllegalStateException("Missing stream configuration map for ${cand.openCameraId}")

                        val bindPhysRaw = attempt.useRaw &&
                            cand.physicalCameraId != null &&
                            Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
                        val physChars = if (bindPhysRaw) {
                            try { cameraManager.getCameraCharacteristics(cand.physicalCameraId!!) } catch (_: Exception) { null }
                        } else {
                            null
                        }

                        activeLensId = attempt.bucket.id
                        activeOpenCameraId = attempt.candidate.openCameraId
                        activeSupportsRaw = attempt.useRaw
                        activeChars = chars
                        activeStillChars = physChars ?: chars
                        activePhysicalCameraId = if (physChars != null) cand.physicalCameraId else null
                        activeZoomRatio = cand.zoomRatioOverride
                        activeWbGainR = cand.wbGainR
                        activeWbGainB = cand.wbGainB
                        val stillOis = (physChars ?: chars).get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                        activeOisSupported = if (stillOis != null) {
                            stillOis.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON)
                        } else {
                            cand.oisSupported
                        }
                        activeHalMaxExpMs = cand.halMaxExpMs
                        activeFocal35mm = cand.focal35mm.coerceIn(10.0, 300.0)
                        activeOrientationFix = cand.orientationFix
                        sensorOrientation = (physChars ?: chars).get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
                        activeLensFacing = chars.get(CameraCharacteristics.LENS_FACING) ?: CameraCharacteristics.LENS_FACING_BACK
                        ensureAuxFlashDiscoveryAndCallbackLocked()
                        lastAeHasTelemetry = false
                        lastAePostRawBoost = 100
                        warmUpLocationAsync()

                        val previewSizes = map.getOutputSizes(SurfaceTexture::class.java) ?: arrayOf(Size(1440, 1080))
                        previewSize = chooseBest4by3PreviewSize(previewSizes)

                        val st = currentTextureEntry.surfaceTexture()
                        st.setDefaultBufferSize(previewSize.width, previewSize.height)
                        previewSurface?.release()
                        previewSurface = Surface(st)

                        // Still ImageReader (RAW_SENSOR preferred with hardware pixel binning, JPEG fallback)
                        closeStillReaderSafely(stillReader)
                        if (attempt.useRaw) {
                            val stillCharsForRaw = physChars ?: chars
                            val stillMap = stillCharsForRaw.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: map
                            val rawSizes = stillMap.getOutputSizes(ImageFormat.RAW_SENSOR)
                            if (rawSizes.isNullOrEmpty()) {
                                failedRawLensIds.add(cand.id)
                                tryAttempt(index + 1, "RAW sizes empty for ${cand.id}")
                                return
                            }
                            val rawActiveArr = stillCharsForRaw.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
                                ?: stillCharsForRaw.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                            val bestRaw = chooseHardwareBinnedStillSize(rawSizes, rawActiveArr, preferActiveMatch = true)
                            stillReader = try {
                        ImageReader.newInstance(bestRaw.width, bestRaw.height, ImageFormat.RAW_SENSOR, 4)
                    } catch (_: Throwable) {
                        ImageReader.newInstance(bestRaw.width, bestRaw.height, ImageFormat.RAW_SENSOR, 3)
                    }
                        } else {
                            val jpegSizes = map.getOutputSizes(ImageFormat.JPEG)
                            if (jpegSizes.isNullOrEmpty()) {
                                failedLensIds.add(cand.id)
                                tryAttempt(index + 1, "JPEG sizes empty for ${cand.id}")
                                return
                            }
                            val bestJpeg = chooseHardwareBinnedStillSize(jpegSizes)
                            stillReader = ImageReader.newInstance(bestJpeg.width, bestJpeg.height, ImageFormat.JPEG, 4)
                        }
                        zslFallbackDisabled = false
                        onDemandCaptureWaiting.set(false)
                        clearZslRing()
                        stillReader!!.setOnImageAvailableListener({ reader ->
                            handleStillReaderImage(reader)
                        }, subPreviewHandler ?: handler)

                        // Lightweight YUV ImageReader for 2fps sub-preview + scene-change luma tracking (3 buffers)
                        subPreviewReader?.close()
                        val yuvSizes = map.getOutputSizes(ImageFormat.YUV_420_888) ?: arrayOf(Size(320, 240))
                        val subSize = chooseSubPreviewSize(yuvSizes)
                        subPreviewReader = ImageReader.newInstance(subSize.width, subSize.height, ImageFormat.YUV_420_888, 3)
                        subPreviewReader!!.setOnImageAvailableListener({ reader ->
                            val img = reader.acquireLatestImage() ?: return@setOnImageAvailableListener
                            try {
                                handleSubPreviewImage(img)
                            } finally {
                                img.close()
                            }
                        }, subPreviewHandler ?: handler)

                        // Reset AF/AE lock and initialize Auto-AE zero-point calibration on lens switch
                        cancelSplitAeRelock()
                        lockMode = AfAeLockMode.AUTO
                        afRegion = null
                        aeRegions = null
                        lockedLumaGrid = null
                        tapLockChangeStreak = 0
                        lastAutoAeHasTelemetry = false
                        lastAutoAeExposureNs = 0L
                        lastAutoAeIso = 0
                        lastAutoAePostRawBoost = 100
                        spotAeHalPreviewMaxExpNs = Long.MAX_VALUE
                        for (i in previewExpRing.indices) {
                            previewExpRing[i] = null
                        }
                        resetTapMotionUnlockState()
                        clearLockedAeSnapshot()
                        initDefaultAutoMeterBias(chars)
                        capturingNow.set(false)

                        if (openGeneration.get() != gen) {
                            activity.runOnUiThread {
                                result.error("CANCELLED", "Camera open superseded", null)
                            }
                            return
                        }
                        val responded = AtomicBoolean(false)
                        cameraManager.openCamera(cand.openCameraId, object : CameraDevice.StateCallback() {
                            override fun onOpened(device: CameraDevice) {
                                if (openGeneration.get() != gen) {
                                    try { device.close() } catch (_: Exception) {}
                                    if (responded.compareAndSet(false, true)) {
                                        activity.runOnUiThread {
                                            result.error("CANCELLED", "Camera open superseded", null)
                                        }
                                    }
                                    return
                                }
                                cameraDevice = device
                                createPreviewSession { ok, err ->
                                    if (openGeneration.get() != gen) {
                                        if (cameraDevice === device) {
                                            try { captureSession?.close() } catch (_: Exception) {}
                                            captureSession = null
                                            try { device.close() } catch (_: Exception) {}
                                            cameraDevice = null
                                        }
                                        if (responded.compareAndSet(false, true)) {
                                            activity.runOnUiThread {
                                                result.error("CANCELLED", "Camera open superseded", null)
                                            }
                                        }
                                        return@createPreviewSession
                                    }
                                    if (responded.compareAndSet(false, true)) {
                                        if (ok) {
                                            lastWorkingLensId = cand.id
                                            val resolvedLens = attempt.bucket.copy(supportsRaw = attempt.useRaw)
                                            val info = buildCameraInfoMap(chars, resolvedLens)
                                            activity.runOnUiThread { result.success(info) }
                                        } else {
                                            android.util.Log.w(
                                                "PhotonCameraController",
                                                "createPreviewSession failed (cand=${cand.id}, useRaw=${attempt.useRaw}): $err",
                                            )
                                            if (attempt.useRaw) {
                                                failedRawLensIds.add(cand.id)
                                            } else {
                                                failedLensIds.add(cand.id)
                                            }
                                            tryAttempt(index + 1, err ?: "Session configure failed for ${cand.id}")
                                        }
                                    }
                                }
                            }

                            override fun onDisconnected(device: CameraDevice) {
                                try { device.close() } catch (_: Exception) {}
                                if (cameraDevice === device) {
                                    cameraDevice = null
                                    captureSession = null
                                }
                                if (openGeneration.get() != gen) {
                                    if (responded.compareAndSet(false, true)) {
                                        activity.runOnUiThread {
                                            result.error("CANCELLED", "Camera open superseded", null)
                                        }
                                    }
                                    return
                                }
                                // Never blacklist on transient onDisconnected (e.g., split-screen/overlay focus changes)
                                if (responded.compareAndSet(false, true)) {
                                    tryAttempt(index + 1, "Camera ${cand.id} disconnected")
                                }
                            }

                            override fun onError(device: CameraDevice, error: Int) {
                                try { device.close() } catch (_: Exception) {}
                                if (cameraDevice === device) {
                                    cameraDevice = null
                                    captureSession = null
                                }
                                if (openGeneration.get() != gen) {
                                    if (responded.compareAndSet(false, true)) {
                                        activity.runOnUiThread {
                                            result.error("CANCELLED", "Camera open superseded", null)
                                        }
                                    }
                                    return
                                }
                                val isTransient = error == CameraDevice.StateCallback.ERROR_CAMERA_IN_USE ||
                                    error == CameraDevice.StateCallback.ERROR_MAX_CAMERAS_IN_USE ||
                                    error == CameraDevice.StateCallback.ERROR_CAMERA_DISABLED
                                if (responded.compareAndSet(false, true)) {
                                    if (!isTransient) {
                                        failedLensIds.add(cand.id)
                                    }
                                    tryAttempt(index + 1, "Camera ${cand.id} error $error")
                                }
                            }
                        }, handler)
                    } catch (e: Exception) {
                        if (openGeneration.get() != gen) {
                            activity.runOnUiThread {
                                result.error("CANCELLED", "Camera open superseded", null)
                            }
                            return
                        }
                        android.util.Log.w(
                            "PhotonCameraController",
                            "openCamera attempt failed (cand=${cand.id}, useRaw=${attempt.useRaw}): ${e.message}",
                        )
                        if (attempt.useRaw) {
                            failedRawLensIds.add(cand.id)
                        } else {
                            failedLensIds.add(cand.id)
                        }
                        tryAttempt(index + 1, e.message ?: e.toString())
                    }
                }

                tryAttempt(0, null)
            } catch (e: Exception) {
                activity.runOnUiThread {
                    result.error("OPEN_ERROR", e.message ?: e.toString(), null)
                }
            }
        }
    }

    private fun resolveEffectiveIsoRange(): Pair<Int, Int> {
        val sensorChars = activeStillChars ?: activeChars
        val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            sensorChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                ?: activeChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
        } else null
        val minIso = isoRange?.lower ?: 50
        val maxAnalog = isoRange?.upper ?: 3200
        val maxBoost = boostRange?.upper ?: 100
        val maxTotal = ((maxAnalog.toDouble() * maxBoost.toDouble()) / 100.0).roundToInt().coerceAtLeast(minIso)
        return Pair(minIso, maxTotal)
    }

    private fun resolveEffectiveExposureRange(): Pair<Long, Long> {
        var minNs = Long.MAX_VALUE
        var maxNs = 0L
        val candidates = mutableListOf<CameraCharacteristics?>()
        candidates.add(activeChars)
        candidates.add(activeStillChars)
        val physId = activePhysicalCameraId
        if (physId != null) {
            try {
                candidates.add(cameraManager.getCameraCharacteristics(physId))
            } catch (_: Exception) {}
        }
        for (c in candidates) {
            val r = c?.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE) ?: continue
            if (r.lower in 1L until minNs) minNs = r.lower
            if (r.upper > maxNs) maxNs = r.upper
        }
        if (minNs == Long.MAX_VALUE || minNs <= 0L) minNs = 100_000L
        // Logical multi-cam HALs (e.g. 1x/3x on Samsung) often cap SENSOR_INFO_EXPOSURE_TIME_RANGE
        // at 1/7s (~142ms) even when the underlying sensor supports 1s+ in manual/still mode.
        val effectiveMaxNs = max(maxNs, 2_000_000_000L)
        return Pair(minNs, effectiveMaxNs)
    }

    private fun buildCameraInfoMap(chars: CameraCharacteristics, active: LensInfo): Map<String, Any?> {
        val evRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        val evStep = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)
        val (expMinNs, expMaxNs) = resolveEffectiveExposureRange()
        val (minIso, maxTotalIso) = resolveEffectiveIsoRange()
        val portrait = (sensorOrientation == 90 || sensorOrientation == 270)
        val dispW = if (portrait) previewSize.height else previewSize.width
        val dispH = if (portrait) previewSize.width else previewSize.height
        return mapOf(
            "sessionGeneration" to openGeneration.get(),
            "textureId" to (textureEntry?.id() ?: -1L),
            "previewWidth" to dispW,
            "previewHeight" to dispH,
            "sensorOrientation" to sensorOrientation,
            "orientationFix" to activeOrientationFix,
            "deviceOrientation" to deviceRotationDeg,
            "activeLensId" to active.id,
            "activeLensFacing" to active.facing,
            "supportsRaw" to active.supportsRaw,
            "hasFlash" to (resolveFlashSource(
                chars = chars,
                openCamId = activeOpenCameraId,
                lensId = active.id,
                facing = if (active.facing == "front") CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK,
            ) != FlashSource.NONE),
            "flashSource" to resolveFlashSource(
                chars = chars,
                openCamId = activeOpenCameraId,
                lensId = active.id,
                facing = if (active.facing == "front") CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK,
            ).wire,
            "minEvSteps" to (evRange?.lower ?: -12),
            "maxEvSteps" to (evRange?.upper ?: 12),
            "evStep" to (evStep?.toDouble() ?: (1.0 / 3.0)),
            "minExposureNs" to expMinNs,
            "maxExposureNs" to expMaxNs,
            "minIso" to minIso,
            "maxTotalIso" to maxTotalIso,
            "hwMaxAnalogIso" to (chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)?.upper ?: maxTotalIso),
            "lenses" to availableLenses.map {
                mapOf(
                    "id" to it.id,
                    "label" to it.label,
                    "zoomRatio" to it.zoomRatio,
                    "supportsRaw" to it.supportsRaw,
                    "facing" to it.facing,
                )
            },
        )
    }

    /**
     * Prefer native sensor hardware pixel binning (e.g. 12MP 4-in-1 / 9-in-1 Quad/Nona-Bayer RAW)
     * when a high-MP camera (>= 28MP) exposes both unbinned full-res and hardware-binned 8-18MP 4:3
     * output sizes in the default SCALER_STREAM_CONFIGURATION_MAP. Completely independent of
     * Photon Meteor's software pixel binning.
     */
    private fun chooseHardwareBinnedStillSize(
        sizes: Array<Size>,
        activeArray: Rect? = null,
        preferActiveMatch: Boolean = false,
    ): Size {
        if (preferActiveMatch && activeArray != null && activeArray.width() > 0 && activeArray.height() > 0) {
            val aw = activeArray.width()
            val ah = activeArray.height()
            val activePx = aw.toLong() * ah.toLong()
            val exact = sizes.firstOrNull { it.width == aw && it.height == ah }
            if (exact != null && activePx < 28_000_000L) {
                return exact
            }
            if (activePx >= 28_000_000L) {
                // For high-MP sensors, prefer an exact integer divisor of ActiveArray (e.g., 1/2x1/2)
                // so DngCreator and OEM HAL RAW_SENSOR stride stay strictly aligned.
                val intBinned = sizes.filter { s ->
                    val px = s.width.toLong() * s.height.toLong()
                    px in 8_000_000L..18_000_000L &&
                        (aw % max(s.width, 1) == 0 && ah % max(s.height, 1) == 0)
                }
                if (intBinned.isNotEmpty()) {
                    return intBinned.maxByOrNull { it.width.toLong() * it.height.toLong() }!!
                }
                if (exact != null) {
                    return exact
                }
            }
        }
        val maxPx = sizes.maxOf { it.width.toLong() * it.height.toLong() }
        if (maxPx >= 28_000_000L) {
            val binned4by3 = sizes.filter { s ->
                val px = s.width.toLong() * s.height.toLong()
                val aspect = s.width.toDouble() / max(s.height, 1)
                px in 8_000_000L..18_000_000L && abs(aspect - (4.0 / 3.0)) < 0.12
            }
            if (binned4by3.isNotEmpty()) {
                return binned4by3.maxByOrNull { it.width.toLong() * it.height.toLong() }!!
            }
        }
        return sizes.maxByOrNull { it.width.toLong() * it.height.toLong() }!!
    }

    private fun chooseBest4by3PreviewSize(sizes: Array<Size>): Size {
        val capped = sizes.filter { max(it.width, it.height) <= 1920 && min(it.width, it.height) >= 480 }
        val pool = if (capped.isNotEmpty()) capped else sizes.toList()
        return pool.sortedWith(
            compareBy<Size> { abs((it.width.toDouble() / max(it.height, 1)) - (4.0 / 3.0)) }
                .thenByDescending { it.width.toLong() * it.height.toLong() }
        ).first()
    }

    private fun chooseSubPreviewSize(sizes: Array<Size>): Size {
        val targetShort = 240
        return sizes.minByOrNull { s ->
            val shortSide = min(s.width, s.height)
            val aspectErr = abs((s.width.toDouble() / max(s.height, 1)) - (4.0 / 3.0))
            abs(shortSide - targetShort) + (aspectErr * 180.0).roundToInt()
        } ?: Size(320, 240)
    }

    private fun createPreviewSession(
        includeSubPreview: Boolean = true,
        bindPreviewToPhysical: Boolean = !platformPolicy.avoidPhysicalPreviewBinding,
        bindStillToPhysical: Boolean = true,
        onReady: (Boolean, String?) -> Unit,
    ) {
        val device = cameraDevice ?: return onReady(false, "Camera closed")
        val pSurf = previewSurface ?: return onReady(false, "Preview surface missing")
        val sSurf = stillReader?.surface ?: return onReady(false, "Still reader missing")
        val subSurf = if (includeSubPreview) subPreviewReader?.surface else null
        val physId = activePhysicalCameraId
        val wantPhysPreview = physId != null && bindPreviewToPhysical && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
        val wantPhysStill = physId != null && bindStillToPhysical && (activeSupportsRaw || wantPhysPreview) && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
        subPreviewDisabledByFallback = !includeSubPreview
        previewBoundToPhysical = wantPhysPreview
        val attemptHandled = AtomicBoolean(false)

        fun retryFallback(reason: String?) {
            if (!attemptHandled.compareAndSet(false, true)) return
            if (wantPhysPreview) {
                // Fallback 1: OEM HAL rejected binding preview/subPreview to physical sub-camera;
                // retry with logical preview + physical RAW still.
                createPreviewSession(
                    includeSubPreview = includeSubPreview,
                    bindPreviewToPhysical = false,
                    bindStillToPhysical = bindStillToPhysical,
                    onReady = onReady,
                )
            } else if (includeSubPreview && subSurf != null) {
                // Fallback 2: drop YUV sub-preview stream if 3-surface exceeds HAL stream quota.
                try { subPreviewReader?.close() } catch (_: Exception) {}
                subPreviewReader = null
                createPreviewSession(
                    includeSubPreview = false,
                    bindPreviewToPhysical = false,
                    bindStillToPhysical = bindStillToPhysical,
                    onReady = onReady,
                )
            } else if (wantPhysStill) {
                // Fallback 3: OEM HAL rejected setPhysicalCameraId even on still stream;
                // retry as a pure logical session without physical stream binding.
                lastOpenFallbackEvent = "SESSION_FALLBACK_DROP_PHYS_STILL(phys=$physId, reason=${reason ?: "unknown"})"
                android.util.Log.w("PhotonCameraController", lastOpenFallbackEvent!!)
                createPreviewSession(
                    includeSubPreview = false,
                    bindPreviewToPhysical = false,
                    bindStillToPhysical = false,
                    onReady = onReady,
                )
            } else {
                onReady(false, reason ?: "CameraCaptureSession configuration failed")
            }
        }

        val stateCb = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(session: CameraCaptureSession) {
                if (!attemptHandled.compareAndSet(false, true)) return
                captureSession = session
                cameraSessionOpenedMs = System.currentTimeMillis()
                updateRepeatingPreview(triggerAf = false)
                onReady(true, null)
            }

            override fun onConfigureFailed(session: CameraCaptureSession) {
                retryFallback("CameraCaptureSession configuration failed")
            }
        }
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val pCfg = OutputConfiguration(pSurf)
                val sCfg = OutputConfiguration(sSurf)
                val cfgs = mutableListOf(pCfg, sCfg)
                val subCfg = subSurf?.let { OutputConfiguration(it) }
                if (subCfg != null) cfgs.add(subCfg)
                if (physId != null) {
                    if (wantPhysStill) {
                        sCfg.setPhysicalCameraId(physId)
                    }
                    if (wantPhysPreview) {
                        // Bind Preview & SubPreview to the physical telephoto/ultrawide sensor too,
                        // preventing low-light digital-crop fallback and aligning AE/AWB directly on physId.
                        pCfg.setPhysicalCameraId(physId)
                        subCfg?.setPhysicalCameraId(physId)
                    }
                }
                // Force standard sRGB SDR dynamic range on API 33+ so Flutter Texture never
                // misinterprets wide-gamut P3/HLG preview buffers as sRGB (fixes orange/red cast).
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    try {
                        pCfg.dynamicRangeProfile = DynamicRangeProfiles.STANDARD
                        subCfg?.dynamicRangeProfile = DynamicRangeProfiles.STANDARD
                    } catch (_: Exception) {
                    }
                }
                val sessionCfg = SessionConfiguration(
                    SessionConfiguration.SESSION_REGULAR,
                    cfgs,
                    { runnable -> cameraHandler?.post(runnable) ?: runnable.run() },
                    stateCb,
                )
                device.createCaptureSession(sessionCfg)
            } else {
                val surfs = if (subSurf != null) listOf(pSurf, sSurf, subSurf) else listOf(pSurf, sSurf)
                @Suppress("DEPRECATION")
                device.createCaptureSession(surfs, stateCb, cameraHandler)
            }
        } catch (e: CameraAccessException) {
            val fatal = e.reason == CameraAccessException.CAMERA_ERROR ||
                e.reason == CameraAccessException.CAMERA_DISCONNECTED ||
                e.reason == CameraAccessException.CAMERA_DISABLED
            if (fatal) {
                if (attemptHandled.compareAndSet(false, true)) {
                    onReady(false, "Fatal CameraAccessException(${e.reason}): ${e.message}")
                }
            } else {
                retryFallback("CameraAccessException(${e.reason}): ${e.message}")
            }
        } catch (e: Exception) {
            retryFallback(e.message)
        }
    }

    private fun initDefaultAutoMeterBias(chars: CameraCharacteristics?) {
        val evRange = chars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        val evStep = chars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
        if (evRange != null && evStep > 1e-4 && evRange.upper > 0) {
            // Start with +1.0 EV zero-point offset to counter OEM HAL DRC/LTM underexposure;
            // closed-loop feedback in handleSubPreviewImage fine-tunes this to [0.0, +1.5 EV].
            autoMeterBiasSteps = (1.0 / evStep).roundToInt().coerceIn(0, evRange.upper)
        } else {
            autoMeterBiasSteps = 0
        }
        lastAutoMeterAdjustMs = 0L
    }

    private fun resolveEffectiveEvSteps(): Int {
        val raw = evSteps + autoMeterBiasSteps
        val evRange = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        return if (evRange != null) raw.coerceIn(evRange.lower, evRange.upper) else raw
    }

    private fun chooseAutoPreviewFpsRange(chars: CameraCharacteristics?): android.util.Range<Int>? {
        val fpsRanges = chars?.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?: return null
        if (fpsRanges.isEmpty()) return null
        // Prefer wide variable FPS ranges (e.g. [5, 30], [7, 30], [10, 30], [15, 30]) so bright
        // scenes stay smooth at 30fps while dark scenes allow AE shutter to drop below 1/33s.
        val variable = fpsRanges.filter { it.lower < it.upper && it.upper >= 24 }
        if (variable.isNotEmpty()) {
            return variable.sortedWith(
                compareByDescending<android.util.Range<Int>> { it.lower <= 10 && it.upper in 24..30 }
                    .thenByDescending { it.upper in 24..30 }
                    .thenBy { it.lower }
            ).firstOrNull()
        }
        return fpsRanges.sortedWith(
            compareByDescending<android.util.Range<Int>> { it.upper >= 24 }
                .thenBy { it.lower }
                .thenByDescending { it.upper }
        ).firstOrNull()
    }

    /**
     * Round 189 (v1.3.5): Unified Camera2 optical & sensor metadata request setup across all
     * preview, ZSL, single RAW, HDR burst, Debug, and calibration request builders.
     */
    private fun applyCamera2OpticalAndStatsRequests(
        req: CaptureRequest.Builder,
        chars: CameraCharacteristics?,
        isRawCapable: Boolean,
    ) {
        if (chars == null) return
        try {
            val shadingModes = chars.get(CameraCharacteristics.SHADING_AVAILABLE_MODES)
            if (shadingModes != null) {
                when {
                    isRawCapable && shadingModes.contains(CameraMetadata.SHADING_MODE_HIGH_QUALITY) ->
                        req.set(CaptureRequest.SHADING_MODE, CameraMetadata.SHADING_MODE_HIGH_QUALITY)
                    shadingModes.contains(CameraMetadata.SHADING_MODE_FAST) ->
                        req.set(CaptureRequest.SHADING_MODE, CameraMetadata.SHADING_MODE_FAST)
                    shadingModes.contains(CameraMetadata.SHADING_MODE_HIGH_QUALITY) ->
                        req.set(CaptureRequest.SHADING_MODE, CameraMetadata.SHADING_MODE_HIGH_QUALITY)
                }
            }
        } catch (_: Exception) {}

        if (isRawCapable) {
            try {
                req.set(
                    CaptureRequest.STATISTICS_LENS_SHADING_MAP_MODE,
                    CameraMetadata.STATISTICS_LENS_SHADING_MAP_MODE_ON,
                )
            } catch (_: Exception) {}
            try {
                val hpMapModes = chars.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_HOT_PIXEL_MAP_MODES)
                if (hpMapModes != null && hpMapModes.any { it }) {
                    req.set(CaptureRequest.STATISTICS_HOT_PIXEL_MAP_MODE, true)
                }
            } catch (_: Exception) {}
        }

        try {
            val oisModes = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
            if (oisModes != null && oisModes.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON)) {
                req.set(
                    CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE,
                    CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON,
                )
                try {
                    req.set(
                        CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE,
                        CameraMetadata.CONTROL_VIDEO_STABILIZATION_MODE_OFF,
                    )
                } catch (_: Exception) {}
            }
        } catch (_: Exception) {}

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            try {
                val oisDataModes = chars.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_OIS_DATA_MODES)
                if (oisDataModes != null && oisDataModes.contains(CameraMetadata.STATISTICS_OIS_DATA_MODE_ON)) {
                    req.set(
                        CaptureRequest.STATISTICS_OIS_DATA_MODE,
                        CameraMetadata.STATISTICS_OIS_DATA_MODE_ON,
                    )
                }
            } catch (_: Exception) {}
        }
    }

    /**
     * Round 189 (v1.3.5): Appends unified Camera2 Optical & Sensor API Metadata diagnostics
     * and returns structured telemetry for auto-calibration UI badges.
     */
    private fun appendCamera2OpticalAndSensorApiDiag(
        sb: StringBuilder,
        chars: CameraCharacteristics,
        res: CaptureResult,
        dngFile: File?,
    ): Map<String, Any?> {
        sb.appendLine("--- Camera2 Optical & Sensor API Metadata ---")
        var lscAvailable = false
        var lscIsIdentity = true
        var lscMaxGain = 1.0
        var noiseProfileAvailable = false
        val staticWl = chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL)
        var dynWl: Int? = null
        var hotPixelCount = 0
        var oisModeActive = false
        var oisSampleCount = 0
        var rollingShutterMs = -1.0

        val dngTagBytes = mutableMapOf<Int, Int>()
        if (dngFile != null && dngFile.exists() && dngFile.length() > 16) {
            try {
                RandomAccessFile(dngFile, "r").use { raf ->
                    val hdr = ByteArray(8)
                    raf.readFully(hdr)
                    val le = hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte()
                    val order = if (le) ByteOrder.LITTLE_ENDIAN else ByteOrder.BIG_ENDIAN
                    val ifd0Off = ByteBuffer.wrap(hdr, 4, 4).order(order).getInt(0).toLong() and 0xFFFFFFFFL
                    if (ifd0Off in 8 until raf.length() - 2) {
                        raf.seek(ifd0Off)
                        val cntB = ByteArray(2)
                        raf.readFully(cntB)
                        val cnt = ByteBuffer.wrap(cntB).order(order).getShort(0).toInt() and 0xFFFF
                        val eBuf = ByteArray(cnt.coerceAtMost(256) * 12)
                        raf.readFully(eBuf)
                        val bb = ByteBuffer.wrap(eBuf).order(order)
                        for (i in 0 until cnt.coerceAtMost(256)) {
                            val tag = bb.getShort(i * 12).toInt() and 0xFFFF
                            val typ = bb.getShort(i * 12 + 2).toInt() and 0xFFFF
                            val c = bb.getInt(i * 12 + 4)
                            if (tag == 0xC74C || tag == 0xC74D || tag == 0xC74E || tag == 0xC761 || tag == 0xC61D) {
                                val elemBytes = when (typ) { 3, 8 -> 2; 4, 9, 11 -> 4; 5, 10, 12 -> 8; else -> 1 }
                                dngTagBytes[tag] = c * elemBytes
                            }
                        }
                    }
                }
            } catch (_: Exception) {}
        }

        val lscMap = try { res.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) } catch (_: Exception) { null }
        val shadingMode = try { res.get(CaptureResult.SHADING_MODE) } catch (_: Exception) { null }
        if (lscMap != null && lscMap.rowCount > 0 && lscMap.columnCount > 0) {
            lscAvailable = true
            val rows = lscMap.rowCount
            val cols = lscMap.columnCount
            val minCh = DoubleArray(4) { Double.POSITIVE_INFINITY }
            val maxCh = DoubleArray(4) { Double.NEGATIVE_INFINITY }
            var allOne = true
            for (r in 0 until rows) {
                for (c in 0 until cols) {
                    val g = lscMap.getGainFactorVector(c, r)
                    val vals = doubleArrayOf(g.red.toDouble(), g.greenEven.toDouble(), g.greenOdd.toDouble(), g.blue.toDouble())
                    for (k in 0..3) {
                        if (kotlin.math.abs(vals[k] - 1.0) > 1e-3) allOne = false
                        if (vals[k] < minCh[k]) minCh[k] = vals[k]
                        if (vals[k] > maxCh[k]) maxCh[k] = vals[k]
                    }
                }
            }
            lscIsIdentity = allOne
            lscMaxGain = maxCh.maxOrNull() ?: 1.0
            sb.appendLine(
                String.format(
                    Locale.US,
                    "  LSC: %dx%d isIdentity=%s shadingMode=%s min=[%.2f,%.2f,%.2f,%.2f] max=[%.2f,%.2f,%.2f,%.2f] dng(0xC74D=%dB,0xC74E=%dB)",
                    rows, cols, allOne, shadingMode,
                    minCh[0], minCh[1], minCh[2], minCh[3],
                    maxCh[0], maxCh[1], maxCh[2], maxCh[3],
                    dngTagBytes[0xC74D] ?: 0, dngTagBytes[0xC74E] ?: 0,
                ),
            )
        } else {
            sb.appendLine("  LSC: unavailable shadingMode=$shadingMode dng(0xC74D=${dngTagBytes[0xC74D] ?: 0}B,0xC74E=${dngTagBytes[0xC74E] ?: 0}B)")
        }

        val np = try { res.get(CaptureResult.SENSOR_NOISE_PROFILE) } catch (_: Exception) { null }
        if (np != null && np.isNotEmpty()) {
            noiseProfileAvailable = true
            val meanO = np.map { it.second.coerceAtLeast(0.0) }.average()
            val sigma0 = kotlin.math.sqrt(meanO)
            val evFloor = if (sigma0 > 1e-9) log2(sigma0) else -30.0
            val pairStr = np.joinToString(",") { p -> String.format(Locale.US, "(%.2e,%.2e)", p.first, p.second) }
            sb.appendLine(
                String.format(
                    Locale.US,
                    "  NoiseProfile: ch=%d sigma0=%.5f (%.1f EV) pairs=[%s] dng(0xC761=%dB)",
                    np.size, sigma0, evFloor, pairStr, dngTagBytes[0xC761] ?: 0,
                ),
            )
        } else {
            sb.appendLine("  NoiseProfile: unavailable dng(0xC761=${dngTagBytes[0xC761] ?: 0}B)")
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            dynWl = try { res.get(CaptureResult.SENSOR_DYNAMIC_WHITE_LEVEL) } catch (_: Exception) { null }
        }
        val wlDelta = if (staticWl != null && dynWl != null) dynWl - staticWl else 0
        sb.appendLine("  WhiteLevel: static=$staticWl dynamic=$dynWl delta=$wlDelta")

        val hpSupported = try {
            chars.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_HOT_PIXEL_MAP_MODES)?.any { it } == true
        } catch (_: Exception) { false }
        val hpMap = try { res.get(CaptureResult.STATISTICS_HOT_PIXEL_MAP) } catch (_: Exception) { null }
        hotPixelCount = hpMap?.size ?: 0
        sb.appendLine("  HotPixelMap: supported=$hpSupported count=$hotPixelCount dng(0xC74C=${dngTagBytes[0xC74C] ?: 0}B)")

        val oisSupported = try {
            chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                ?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true
        } catch (_: Exception) { false }
        val oisActual = try { res.get(CaptureResult.LENS_OPTICAL_STABILIZATION_MODE) } catch (_: Exception) { null }
        oisModeActive = oisActual == CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON
        var oisDataSupported = false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            oisDataSupported = try {
                chars.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_OIS_DATA_MODES)
                    ?.contains(CameraMetadata.STATISTICS_OIS_DATA_MODE_ON) == true
            } catch (_: Exception) { false }
            val samples = try { res.get(CaptureResult.STATISTICS_OIS_SAMPLES) } catch (_: Exception) { null }
            oisSampleCount = samples?.size ?: 0
        }
        sb.appendLine("  OIS: supported=$oisSupported activeMode=$oisActual (on=$oisModeActive) oisDataSupported=$oisDataSupported sampleCount=$oisSampleCount")

        val skewNs = try { res.get(CaptureResult.SENSOR_ROLLING_SHUTTER_SKEW) } catch (_: Exception) { null }
        if (skewNs != null && skewNs > 0L) {
            rollingShutterMs = skewNs / 1_000_000.0
            sb.appendLine(String.format(Locale.US, "  RollingShutterSkew: %.2fms (%dns)", rollingShutterMs, skewNs))
        } else {
            sb.appendLine("  RollingShutterSkew: unavailable")
        }

        return mapOf(
            "lscAvailable" to lscAvailable,
            "lscIsIdentity" to lscIsIdentity,
            "lscMaxGain" to lscMaxGain,
            "noiseProfileAvailable" to noiseProfileAvailable,
            "dynWhiteLevel" to dynWl,
            "staticWhiteLevel" to staticWl,
            "hotPixelMapCount" to hotPixelCount,
            "oisModeActive" to oisModeActive,
            "oisSampleCount" to oisSampleCount,
            "rollingShutterMs" to rollingShutterMs,
        )
    }

    private fun applyExposureAndAfToBuilder(
        builder: CaptureRequest.Builder,
        lockForStillCapture: Boolean = false,
    ) {
        builder.set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO)
        builder.set(CaptureRequest.CONTROL_AWB_MODE, CameraMetadata.CONTROL_AWB_MODE_AUTO)
        // Never lock AWB while torch/screen is illuminating for flash prepare, in flash READY
        // standby preview (where lockMode=PERMANENT only holds AF while ambient lighting returns),
        // or during flash capture warm-up.
        val allowAwbLock = lockForStillCapture ||
            (lockMode != AfAeLockMode.AUTO &&
                flashPrepState != FlashPrepState.PREPARING &&
                flashPrepState != FlashPrepState.READY &&
                !flashCaptureActive)
        builder.set(CaptureRequest.CONTROL_AWB_LOCK, allowAwbLock)
        builder.set(CaptureRequest.CONTROL_EFFECT_MODE, CameraMetadata.CONTROL_EFFECT_MODE_OFF)
        builder.set(CaptureRequest.CONTROL_SCENE_MODE, CameraMetadata.CONTROL_SCENE_MODE_DISABLED)
        try {
            builder.set(
                CaptureRequest.CONTROL_AE_ANTIBANDING_MODE,
                resolveAntibandingCaptureMode(activeChars),
            )
        } catch (_: Exception) {}
        val manualNs = manualShutterNs
        val manualIsoVal = manualIso
        val sensorChars = activeStillChars ?: activeChars
        val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
        val (effIsoMin, effIsoMaxTotal) = resolveEffectiveIsoRange()
        val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            sensorChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                ?: activeChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
        } else null
        fun applyTotalIso(targetIsoRaw: Int) {
            val totalClamped = targetIsoRaw.coerceIn(effIsoMin, effIsoMaxTotal)
            val clampedIso = if (isoRange != null) totalClamped.coerceIn(isoRange.lower, isoRange.upper) else totalClamped.coerceIn(50, 6400)
            val overflowBoost = if (totalClamped > clampedIso && clampedIso > 0) {
                ((totalClamped.toDouble() / clampedIso.toDouble()) * 100.0).roundToInt()
            } else 100
            val clampedBoost = if (boostRange != null) overflowBoost.coerceIn(boostRange.lower, boostRange.upper) else overflowBoost.coerceIn(100, 1600)
            builder.set(CaptureRequest.SENSOR_SENSITIVITY, clampedIso)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                try { builder.set(CaptureRequest.CONTROL_POST_RAW_SENSITIVITY_BOOST, clampedBoost) } catch (_: Exception) {}
            }
        }

        if ((flashCaptureActive || (lockForStillCapture && flashPrepState == FlashPrepState.READY)) &&
            flashMeasuredExposureNs > 0L &&
            flashMeasuredIso > 0
        ) {
            val appliedExp = flashMeasuredExposureNs.coerceIn(effExpMinNs, effExpMaxNs)
            val totalFlashIso = ((flashMeasuredIso.toDouble() * flashMeasuredPostRawBoost.coerceIn(100, 1600)) / 100.0)
                .roundToInt()
                .coerceIn(effIsoMin, effIsoMaxTotal)
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(totalFlashIso)
            if (appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (spotAeConverging && spotAeManualOverrideActive && spotAeCmdExpNs > 0L && spotAeCmdIso > 0 && manualNs == null && manualIsoVal == null) {
            val appliedExp = spotAeCmdExpNs.coerceIn(effExpMinNs, effExpMaxNs)
            val totalSpotIso = ((spotAeCmdIso.toDouble() * spotAeCmdBoost.coerceIn(100, 1600)) / 100.0)
                .roundToInt()
                .coerceIn(effIsoMin, effIsoMaxTotal)
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(totalSpotIso)
            if (appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (flashPrepState == FlashPrepState.PREPARING) {
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
            builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, resolveEffectiveEvSteps())
            builder.set(CaptureRequest.CONTROL_AE_LOCK, false)
        } else if (manualNs != null && manualNs > 0L && manualIsoVal != null && manualIsoVal > 0) {
            // Mode M: Both Shutter & ISO manual
            val previewMaxCap = resolvePriorityPreviewMaxExpNs(effExpMinNs, effExpMaxNs)
            val clampedExp = manualNs.coerceIn(effExpMinNs, effExpMaxNs)
            val appliedExp = if (lockForStillCapture) {
                clampedExp
            } else {
                min(clampedExp, previewMaxCap).coerceIn(effExpMinNs, effExpMaxNs)
            }
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(manualIsoVal)
            if (lockForStillCapture && appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (manualNs != null && manualNs > 0L) {
            // Shutter Priority (Tv): Continuous closed-loop YUV-metered ISO (falls back to reciprocal anchor if YUV disabled)
            val previewMaxCap = resolvePriorityPreviewMaxExpNs(effExpMinNs, effExpMaxNs)
            val targetProduct = currentTargetManualProduct()
            val clampedExp = manualNs.coerceIn(effExpMinNs, effExpMaxNs)
            val appliedExp = if (lockForStillCapture) {
                clampedExp
            } else {
                min(clampedExp, previewMaxCap).coerceIn(effExpMinNs, effExpMaxNs)
            }
            val targetIsoRaw = (targetProduct / appliedExp.toDouble()).roundToInt().coerceIn(effIsoMin, effIsoMaxTotal)
            val appliedHwIso = if (isoRange != null) targetIsoRaw.coerceIn(isoRange.lower, isoRange.upper) else targetIsoRaw.coerceIn(50, 6400)
            if (!lockForStillCapture) {
                priorityAeCmdExpNs = appliedExp
                priorityAeCmdIso = appliedHwIso
            }
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(targetIsoRaw)
            if (lockForStillCapture && appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (manualIsoVal != null && manualIsoVal > 0) {
            // ISO Priority (Av/Sv): Continuous closed-loop YUV-metered Shutter (falls back to reciprocal anchor if YUV disabled)
            val previewMaxCap = resolvePriorityPreviewMaxExpNs(effExpMinNs, effExpMaxNs)
            val targetProduct = currentTargetManualProduct()
            val clampedIso = manualIsoVal.coerceIn(effIsoMin, effIsoMaxTotal)
            val solvedExp = priorityAeSolvedCaptureExpNs.takeIf { it > 0L }
                ?: (targetProduct / clampedIso.toDouble()).roundToLong()
            val exactExpNs = solvedExp.coerceIn(effExpMinNs, effExpMaxNs)
            val appliedExp = if (lockForStillCapture) {
                exactExpNs
            } else {
                min(exactExpNs, previewMaxCap).coerceIn(effExpMinNs, effExpMaxNs)
            }
            val appliedHwIso = if (isoRange != null) clampedIso.coerceIn(isoRange.lower, isoRange.upper) else clampedIso.coerceIn(50, 6400)
            if (!lockForStillCapture) {
                priorityAeCmdExpNs = appliedExp
                priorityAeCmdIso = appliedHwIso
            }
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(clampedIso)
            if (lockForStillCapture && appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (lockMode != AfAeLockMode.AUTO && lockedAeHoldActive && lockedAeUseManualHold && lockedAeExposureNs > 0L && lockedAeIso > 0) {
            // Explicitly hold the exact locked AE exposure (with any post-lock EV delta) via AE_MODE_OFF
            // so Camera2 HAL cannot latch an HDR +EV bracket frame onto AE_LOCK after captureBurst.
            val baseExp = lockedAeExposureNs.coerceIn(effExpMinNs, effExpMaxNs)
            val baseTotalIso = (lockedAeIso.toDouble() * (lockedAePostRawBoost.coerceIn(100, 1600) / 100.0)).coerceAtLeast(1.0)
            val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
            val evDeltaStops = (evSteps - lockedAeEvSteps) * evStep
            val appliedExp: Long
            val appliedIso: Int
            if (abs(evDeltaStops) < 1e-4) {
                appliedExp = baseExp
                appliedIso = baseTotalIso.roundToInt().coerceIn(effIsoMin, effIsoMaxTotal)
            } else {
                val targetProduct = (baseExp.toDouble() * baseTotalIso * 2.0.pow(evDeltaStops)).coerceAtLeast(1.0)
                val maxExpCap = if (lockForStillCapture) {
                    effExpMaxNs
                } else {
                    max(baseExp, 100_000_000L).coerceIn(effExpMinNs, effExpMaxNs)
                }
                var scaledExp = baseExp
                var scaledIso = (targetProduct / scaledExp.toDouble()).roundToInt()
                if (scaledIso > effIsoMaxTotal) {
                    scaledIso = effIsoMaxTotal
                    scaledExp = (targetProduct / scaledIso.toDouble()).roundToLong().coerceIn(effExpMinNs, maxExpCap)
                } else if (scaledIso < effIsoMin) {
                    scaledIso = effIsoMin
                    scaledExp = (targetProduct / scaledIso.toDouble()).roundToLong().coerceIn(effExpMinNs, maxExpCap)
                }
                appliedExp = scaledExp
                appliedIso = scaledIso.coerceIn(effIsoMin, effIsoMaxTotal)
            }
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            applyTotalIso(appliedIso)
            if (appliedExp > 33_333_333L) {
                try { builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L)) } catch (_: Exception) {}
            }
        } else if (lockForStillCapture && activeSupportsRaw && lastAeHasTelemetry && lastAeExposureNs > 0L && lastAeIso > 0) {
            // Lock still RAW capture to the exact converged preview exposure time & total ISO (analog + boost);
            // if preview ISO exceeds manual sensor upper bound and post-RAW boost cannot cover it (e.g. 1x dark ISO 5821 > 3200),
            // keep AE_MODE_ON + AE_LOCK so HAL preserves full extended ISO instead of underexposing.
            val clampedExp = lastAeExposureNs.coerceIn(effExpMinNs, effExpMaxNs)
            val effIsoRaw = (lastAeIso.toDouble() * (lastAePostRawBoost.coerceIn(100, 1600) / 100.0)).roundToInt().coerceAtLeast(1)
            val clampedIso = if (isoRange != null) effIsoRaw.coerceIn(isoRange.lower, isoRange.upper) else effIsoRaw.coerceIn(50, 6400)
            val overflowBoost = if (effIsoRaw > clampedIso && clampedIso > 0) {
                ((effIsoRaw.toDouble() / clampedIso.toDouble()) * 100.0).roundToInt()
            } else 100
            val maxBoostAvail = boostRange?.upper ?: 100
            val isoClampedUnrecoverable = (isoRange != null && effIsoRaw > (isoRange.upper * 1.15).roundToInt() && maxBoostAvail <= 100)
            if (isoClampedUnrecoverable) {
                builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
                builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, resolveEffectiveEvSteps())
                builder.set(CaptureRequest.CONTROL_AE_LOCK, true)
            } else {
                val clampedBoost = if (boostRange != null) overflowBoost.coerceIn(boostRange.lower, boostRange.upper) else overflowBoost.coerceIn(100, 1600)
                builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
                builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, clampedExp)
                builder.set(CaptureRequest.SENSOR_SENSITIVITY, clampedIso)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    try { builder.set(CaptureRequest.CONTROL_POST_RAW_SENSITIVITY_BOOST, clampedBoost) } catch (_: Exception) {}
                }
            }
        } else if (autoDarkSlowShutterActive &&
            autoDarkShutterNs > 0L &&
            autoDarkIso > 0 &&
            lockMode == AfAeLockMode.AUTO
        ) {
            val darkCapNs = min(effExpMaxNs, 100_000_000L).coerceAtLeast(effExpMinNs)
            val appliedExp = autoDarkShutterNs.coerceIn(effExpMinNs, darkCapNs)
            val hwIsoMin = (isoRange?.lower ?: effIsoMin).coerceAtLeast(10)
            val hwIsoMax = (isoRange?.upper ?: effIsoMaxTotal).coerceAtLeast(hwIsoMin)
            val appliedIso = autoDarkIso.coerceIn(hwIsoMin, hwIsoMax)
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
            builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, appliedExp)
            builder.set(CaptureRequest.SENSOR_SENSITIVITY, appliedIso)
            try {
                builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(appliedExp, 33_333_333L))
            } catch (_: Exception) {}
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                val bMin = boostRange?.lower ?: 100
                val bMax = boostRange?.upper ?: 100
                val appliedBoost = autoDarkBoost.coerceIn(bMin, bMax)
                try { builder.set(CaptureRequest.CONTROL_POST_RAW_SENSITIVITY_BOOST, appliedBoost) } catch (_: Exception) {}
            }
        } else {
            builder.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
            builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, resolveEffectiveEvSteps())
            val holdAeLock = lockForStillCapture || (lockMode != AfAeLockMode.AUTO && flashPrepState != FlashPrepState.READY)
            builder.set(CaptureRequest.CONTROL_AE_LOCK, holdAeLock)
            // Allow variable FPS (e.g. [5, 30] / [7, 30] / [10, 30]) in Auto mode so AE is NOT locked to
            // 30fps (1/33s with 50Hz antibanding) in dark scenes.
            val autoRange = chooseAutoPreviewFpsRange(activeChars)
            if (autoRange != null) {
                try { builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, autoRange) } catch (_: Exception) {}
            }
        }

        // Disable HAL preview beautification (dynamic LTM shadow-boost & artificial sharpening)
        // so Auto preview, Manual preview, and actual RAW capture align 1:1.
        val tmModes = activeChars?.get(CameraCharacteristics.TONEMAP_AVAILABLE_TONE_MAP_MODES)
        if (tmModes != null && tmModes.contains(CameraMetadata.TONEMAP_MODE_CONTRAST_CURVE)) {
            try {
                builder.set(CaptureRequest.TONEMAP_MODE, CameraMetadata.TONEMAP_MODE_CONTRAST_CURVE)
                builder.set(CaptureRequest.TONEMAP_CURVE, standardSrgbTonemapCurve)
            } catch (_: Exception) {}
        }
        val edgeModes = activeChars?.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES)
        if (edgeModes != null && edgeModes.contains(CameraMetadata.EDGE_MODE_OFF)) {
            try {
                builder.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF)
            } catch (_: Exception) {}
        }

        if (lockForStillCapture && manualNs != null && manualNs > 33_333_333L) {
            // Apply extended frame duration ONLY on single STILL_CAPTURE frames so repeating preview never latches low FPS
            val fpsRanges = activeChars?.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            val slowRange = fpsRanges?.sortedWith(
                compareByDescending<android.util.Range<Int>> { it.upper >= 24 }
                    .thenBy { it.lower }
                    .thenByDescending { it.upper }
            )?.firstOrNull()
            if (slowRange != null) {
                try { builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, slowRange) } catch (_: Exception) {}
            }
            try {
                builder.set(CaptureRequest.SENSOR_FRAME_DURATION, max(manualNs.coerceIn(effExpMinNs, effExpMaxNs), 33_333_333L))
            } catch (_: Exception) {}
        }

        // Enable hardware geometric distortion correction on YUV preview & non-RAW JPEG streams when supported.
        // For RAW STILL_CAPTURE, keep DISTORTION_CORRECTION_MODE OFF so HAL does not zero out
        // CaptureResult.LENS_DISTORTION on RAW frames (RAW Bayer pixels are uncorrected).
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            val distModes = activeChars?.get(CameraCharacteristics.DISTORTION_CORRECTION_AVAILABLE_MODES)
            if (distModes != null) {
                val chosenDist = if (lockForStillCapture && activeSupportsRaw) {
                    if (distModes.contains(CameraMetadata.DISTORTION_CORRECTION_MODE_OFF)) {
                        CameraMetadata.DISTORTION_CORRECTION_MODE_OFF
                    } else null
                } else {
                    when {
                        distModes.contains(CameraMetadata.DISTORTION_CORRECTION_MODE_HIGH_QUALITY) ->
                            CameraMetadata.DISTORTION_CORRECTION_MODE_HIGH_QUALITY
                        distModes.contains(CameraMetadata.DISTORTION_CORRECTION_MODE_FAST) ->
                            CameraMetadata.DISTORTION_CORRECTION_MODE_FAST
                        else -> null
                    }
                }
                if (chosenDist != null) {
                    try { builder.set(CaptureRequest.DISTORTION_CORRECTION_MODE, chosenDist) } catch (_: Exception) {}
                }
            }
        }

        val afSupported = isAfSupported(activeChars)
        if (!afSupported) {
            builder.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_OFF)
        } else if (flashPrepState == FlashPrepState.PREPARING || flashPrepState == FlashPrepState.READY) {
            // Active single-shot AF during flash preparation, and hold locked focus in flash-ready standby.
            builder.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_AUTO)
        } else if (lockMode == AfAeLockMode.AUTO && !lockForStillCapture) {
            builder.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
        } else {
            // Avoid CAF re-scan stall on STILL_CAPTURE when already converged
            builder.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_AUTO)
        }

        if (afSupported) {
            afRegion?.let { builder.set(CaptureRequest.CONTROL_AF_REGIONS, arrayOf(it)) }
        }
        aeRegions?.let { builder.set(CaptureRequest.CONTROL_AE_REGIONS, it) }

        // Ensure native sensor hardware pixel binning (default pixel mode, never unbinned remosaic)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            try {
                builder.set(CaptureRequest.SENSOR_PIXEL_MODE, CameraMetadata.SENSOR_PIXEL_MODE_DEFAULT)
            } catch (_: Exception) {
            }
        }

        // Control torch/flash illumination for flash-ready metering and flash capture
        val hasFlashHw = activeChars?.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
        if (hasFlashHw) {
            val wantTorch = flashTorchActive || flashCaptureActive
            try {
                builder.set(
                    CaptureRequest.FLASH_MODE,
                    if (wantTorch) CameraMetadata.FLASH_MODE_TORCH else CameraMetadata.FLASH_MODE_OFF,
                )
            } catch (_: Exception) {}
        }

        // Apply logical multi-camera optical zoom routing ONLY when preview is not already
        // bound directly to the physical telephoto/ultrawide sensor (avoids double-zoom!).
        val zoom = if (previewBoundToPhysical) null else activeZoomRatio
        if (zoom != null) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val range = activeChars?.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                val clamped = if (range != null) zoom.coerceIn(range.lower, range.upper) else zoom.coerceAtLeast(1.0f)
                builder.set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped)
            } else if (zoom > 1.02f) {
                val activeRect = activeChars?.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                val maxDigital = activeChars?.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1.0f
                if (activeRect != null) {
                    val clamped = zoom.coerceIn(1.0f, maxDigital.coerceAtLeast(1.0f))
                    val cropW = (activeRect.width() / clamped).roundToInt().coerceAtLeast(1)
                    val cropH = (activeRect.height() / clamped).roundToInt().coerceAtLeast(1)
                    val left = (activeRect.width() - cropW) / 2
                    val top = (activeRect.height() - cropH) / 2
                    builder.set(CaptureRequest.SCALER_CROP_REGION, Rect(left, top, left + cropW, top + cropH))
                }
            }
        }
    }

    private fun updateRepeatingPreview(triggerAf: Boolean, cancelAf: Boolean = false) {
        val device = cameraDevice ?: return
        val session = captureSession ?: return
        val pSurf = previewSurface ?: return
        val subSurf = subPreviewReader?.surface
        val attachZslRaw = isZslRingActive() && stillReader?.surface?.isValid == true
        fun buildAndSubmit(includeRawZsl: Boolean) {
            val req = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
            req.addTarget(pSurf)
            if (subSurf != null) {
                req.addTarget(subSurf)
            }
            if (includeRawZsl) {
                stillReader?.surface?.let { sSurf ->
                    if (sSurf.isValid) {
                        req.addTarget(sSurf)
                    }
                }
            }
            applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
            applyExposureAndAfToBuilder(req)
            if (flashCaptureActive) {
                activeFlashCaptureTag?.let { req.setTag(it) }
            } else if (spotAeConverging) {
                spotAeExpectedTag?.let { req.setTag(it) }
            } else if ((manualShutterNs != null || manualIso != null) && priorityAeWaitingApply) {
                priorityAeExpectedTag?.let { req.setTag(it) }
            }
            if (cancelAf && isAfSupported(activeChars)) {
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_CANCEL)
                session.capture(req.build(), previewCaptureCallback, cameraHandler)
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
            }
            if (triggerAf && isAfSupported(activeChars)) {
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START)
                session.capture(req.build(), previewCaptureCallback, cameraHandler)
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
            }
            session.setRepeatingRequest(req.build(), previewCaptureCallback, cameraHandler)
        }
        try {
            buildAndSubmit(attachZslRaw)
        } catch (_: Exception) {
            if (attachZslRaw) {
                // Graceful fallback if HAL rejects RAW_SENSOR in repeating preview
                zslFallbackDisabled = true
                clearZslRing()
                try { buildAndSubmit(false) } catch (_: Exception) {}
            }
        }
    }

    private fun pauseZslRawForBurst() {
        val device = cameraDevice ?: return
        val session = captureSession ?: return
        val pSurf = previewSurface ?: return
        val subSurf = subPreviewReader?.surface
        try {
            val req = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
            req.addTarget(pSurf)
            if (subSurf != null) req.addTarget(subSurf)
            applyExposureAndAfToBuilder(req)
            applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
            session.setRepeatingRequest(req.build(), previewCaptureCallback, cameraHandler)
        } catch (_: Exception) {}
    }

    private val previewCaptureCallback = object : CameraCaptureSession.CaptureCallback() {
        override fun onCaptureCompleted(
            session: CameraCaptureSession,
            request: CaptureRequest,
            result: TotalCaptureResult,
        ) {
            lastPreviewCaptureResult = result
            val nowNano = System.nanoTime()
            val prevNano = lastPreviewFrameNano
            lastPreviewFrameNano = nowNano
            if (prevNano > 0L) {
                val deltaMs = (nowNano - prevNano) / 1_000_000.0
                if (deltaMs in 1.0..2000.0) {
                    emaPreviewFrameDeltaMs = if (emaPreviewFrameDeltaMs <= 0.0) deltaMs else (emaPreviewFrameDeltaMs * 0.8 + deltaMs * 0.2)
                }
            }
            previewFrameCount += 1L
            val activeGen = openGeneration.get()
            if (activeGen > 0L && previewFirstFrameEmittedGen != activeGen) {
                previewFirstFrameEmittedGen = activeGen
                activity.runOnUiThread {
                    try {
                        channel.invokeMethod(
                            "onPreviewFirstFrame",
                            mapOf("generation" to activeGen),
                        )
                    } catch (_: Exception) {}
                }
            }
            val flashLitNow = if (flashCaptureActive || flashTorchActive) isFlashLitResult(request, result) else false
            val allowZslForFlash = !flashCaptureActive || (flashLitNow && flashWarmupSkipLitFrames <= 0)
            if (isZslRingActive() && allowZslForFlash) {
                val sensorTs = result.get(CaptureResult.SENSOR_TIMESTAMP)
                if (sensorTs != null && (!flashCaptureActive || flashCaptureMinSensorTs <= 0L || sensorTs >= flashCaptureMinSensorTs)) {
                    synchronized(zslLock) {
                        zslResults.addLast(Pair(sensorTs, result))
                        while (zslResults.size > 18) {
                            zslResults.removeFirst()
                        }
                    }
                }
            }
            val physId = activePhysicalCameraId
            val physRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                result.physicalCameraTotalResults[physId]
            } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                @Suppress("DEPRECATION")
                result.physicalCameraResults[physId]
            } else {
                null
            }
            val expNs = physRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                ?: result.get(CaptureResult.SENSOR_EXPOSURE_TIME)
            val iso = physRes?.get(CaptureResult.SENSOR_SENSITIVITY)
                ?: result.get(CaptureResult.SENSOR_SENSITIVITY)
            val postRawBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                physRes?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                    ?: result.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                    ?: 100
            } else {
                100
            }
            val physNeutral = extractValidNeutral(physRes)
            val logNeutral = extractValidNeutral(result)
            val prevNeutral = physNeutral ?: logNeutral
            if (prevNeutral != null) {
                lastPreviewNeutral = prevNeutral
                lastPreviewNeutralIsPhysical = (physNeutral != null) || previewBoundToPhysical
            }
            val prevGains = extractValidAwbGains(physRes ?: result) ?: extractValidAwbGains(result)
            if (prevGains != null) {
                lastPreviewAwbGains = prevGains
            }
            val dynBlArr = (physRes ?: result).get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
                ?: result.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
            if (dynBlArr != null && dynBlArr.isNotEmpty()) {
                lastPreviewDynBl = dynBlArr[0].toDouble()
            }
            val tmCurve = (physRes ?: result).get(CaptureResult.TONEMAP_CURVE)
                ?: result.get(CaptureResult.TONEMAP_CURVE)
            updatePreviewTonemapInverseLut(tmCurve)
            if (flashPrepState == FlashPrepState.PREPARING) {
                val nowMs = System.currentTimeMillis()
                val elapsedMs = nowMs - flashPrepStartedMs
                if (manualShutterNs == null && manualIso == null) {
                    if (expNs != null && expNs > 0L) lastAeExposureNs = expNs
                    if (iso != null && iso > 0) lastAeIso = iso
                    lastAePostRawBoost = postRawBoost.coerceIn(100, 1600)
                }

                val needAf = flashPrepWaitAf && isAfSupported(activeChars)
                val afState = result.get(CaptureResult.CONTROL_AF_STATE)
                if (flashLitNow) {
                    flashPrepLitFrames += 1
                }
                // Trigger active single-shot AF once the torch has visibly illuminated >= 2 frames
                // (with 400ms fallback runnable in startFlashPrepare for HALs that omit FLASH_MODE_TORCH).
                if (needAf && !flashPrepAfTriggered && flashPrepLitFrames >= 2 && elapsedMs >= 160L) {
                    flashPrepAfStartRunnable?.let { cameraHandler?.removeCallbacks(it) }
                    flashPrepAfStartRunnable = null
                    flashPrepAfTriggered = true
                    flashPrepAfTriggerMs = nowMs
                    flashPrepSawActiveScan = false
                    updateRepeatingPreview(triggerAf = true)
                }
                if (needAf && flashPrepAfTriggered && afState == CaptureResult.CONTROL_AF_STATE_ACTIVE_SCAN) {
                    flashPrepSawActiveScan = true
                }

                // Start closed-loop Spot-AE for flash once torch has illuminated >=2 frames
                // (or >=260ms fallback) so Spot-AE seeds from real torch-lit exposure.
                if (spotAeFlashPendingStart && (flashPrepLitFrames >= 2 || elapsedMs >= 260L) &&
                    expNs != null && expNs > 0L && iso != null && iso > 0
                ) {
                    spotAeFlashPendingStart = false
                    beginSpotAeLoopLocked(
                        seedExpNs = expNs,
                        seedIso = iso,
                        seedBoost = postRawBoost.coerceIn(100, 1600),
                        forFlash = true,
                        triggerAf = false,
                    )
                }

                if (elapsedMs >= 320L && expNs != null && expNs > 0L && iso != null && iso > 0) {
                    val aeState = result.get(CaptureResult.CONTROL_AE_STATE)
                    val aeSettled = if (spotAeForFlash) {
                        !spotAeFlashPendingStart && !spotAeConverging
                    } else {
                        (aeState == CaptureResult.CONTROL_AE_STATE_CONVERGED ||
                            aeState == CaptureResult.CONTROL_AE_STATE_LOCKED ||
                            aeState == CaptureResult.CONTROL_AE_STATE_FLASH_REQUIRED ||
                            aeState == null)
                    }
                    val afElapsedMs = if (flashPrepAfTriggered) (nowMs - flashPrepAfTriggerMs) else 0L
                    val afFocusedLocked = afState == CaptureResult.CONTROL_AF_STATE_FOCUSED_LOCKED
                    val afNotFocusedLocked = afState == CaptureResult.CONTROL_AF_STATE_NOT_FOCUSED_LOCKED
                    val needAfRetry = needAf && flashPrepAfTriggered && flashPrepAfRetries < 1 && (
                        (afNotFocusedLocked && (flashPrepSawActiveScan || afElapsedMs >= 350L)) ||
                            (!flashPrepSawActiveScan && !afFocusedLocked && afElapsedMs >= 700L)
                        )
                    if (needAfRetry) {
                        flashPrepAfRetries += 1
                        flashPrepAfTriggerMs = nowMs
                        flashPrepSawActiveScan = false
                        android.util.Log.i(
                            "PhotonFlash",
                            "Retrying flash prepare AF (afState=$afState, elapsedMs=$elapsedMs)",
                        )
                        updateRepeatingPreview(triggerAf = true, cancelAf = true)
                    }
                    val afSettled = !needAf ||
                        (!needAfRetry && flashPrepAfTriggered && (
                            (afFocusedLocked && (flashPrepSawActiveScan || afElapsedMs >= 750L)) ||
                                (afNotFocusedLocked && flashPrepAfRetries >= 1 && (flashPrepSawActiveScan || afElapsedMs >= 500L)) ||
                                afElapsedMs >= 2200L
                            ))
                    val expStable = flashPrepPrevExpNs > 0L &&
                        abs(expNs - flashPrepPrevExpNs).toDouble() / max(flashPrepPrevExpNs, 1L) <= 0.08
                    val isoStable = flashPrepPrevIso > 0 &&
                        abs(iso - flashPrepPrevIso).toDouble() / max(flashPrepPrevIso, 1) <= 0.08
                    flashPrepPrevExpNs = expNs
                    flashPrepPrevIso = iso
                    if (expStable && isoStable) {
                        flashPrepStableFrames += 1
                    } else {
                        flashPrepStableFrames = 0
                    }
                    val awbState = result.get(CaptureResult.CONTROL_AWB_STATE)
                    val awbConverged = (awbState == CaptureResult.CONTROL_AWB_STATE_CONVERGED ||
                        awbState == CaptureResult.CONTROL_AWB_STATE_LOCKED ||
                        awbState == null)
                    // Wait until torch is visibly lit AND AE has settled before counting AWB stability,
                    // preventing overexposed early torch frames or stale pre-torch ambient CONVERGED
                    // reports on Samsung HALs from latching warm indoor WB onto LED flash scenes.
                    if (flashLitNow && aeSettled && flashPrepStableFrames >= 2) {
                        if (prevNeutral != null && !isDegenerateUnitRgb(prevNeutral)) {
                            val prevN = flashPrepPrevNeutral
                            val wbStable = prevN != null &&
                                abs(prevNeutral[0] - prevN[0]) / max(prevN[0], 1e-4) <= 0.018 &&
                                abs(prevNeutral[2] - prevN[2]) / max(prevN[2], 1e-4) <= 0.018
                            flashPrepPrevNeutral = prevNeutral.clone()
                            if (wbStable && awbConverged) {
                                flashPrepAwbStableFrames += 1
                            } else {
                                flashPrepAwbStableFrames = 0
                            }
                        }
                    } else {
                        flashPrepPrevNeutral = null
                        flashPrepAwbStableFrames = 0
                    }
                    val awbSettled = (awbConverged && flashPrepAwbStableFrames >= 3) ||
                        (elapsedMs >= 1800L)
                    if ((aeSettled && afSettled && flashPrepStableFrames >= 2 && awbSettled) ||
                        (aeSettled && afSettled && elapsedMs >= 1800L)
                    ) {
                        completeFlashPrepareLocked(expNs, iso, postRawBoost, prevNeutral, prevGains)
                    }
                }
            } else if (!flashCaptureActive && !flashTorchActive && flashPrepState != FlashPrepState.PREPARING) {
                val resFlashMode = result.get(CaptureResult.FLASH_MODE)
                val resFlashState = result.get(CaptureResult.FLASH_STATE)
                val nativeStillLit = (activeChars?.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true) &&
                    (resFlashMode == CameraMetadata.FLASH_MODE_TORCH ||
                        resFlashState == CameraMetadata.FLASH_STATE_FIRED)
                val auxStillLit = auxTorchActive || auxTorchReportedOn
                if (nativeStillLit || auxStillLit) {
                    flashResidualTorchFrames += 1
                    if (flashResidualTorchFrames >= 2 && flashTorchForceOffRetries < 3) {
                        flashResidualTorchFrames = 0
                        flashTorchForceOffRetries += 1
                        cameraHandler?.post {
                            if (!flashCaptureActive && !flashTorchActive && flashPrepState != FlashPrepState.PREPARING) {
                                if (auxTorchActive || auxTorchReportedOn) {
                                    setAuxTorchLocked(false, force = true)
                                }
                                submitExplicitFlashOffFrame(stopRepeatingFirst = true)
                                updateRepeatingPreview(triggerAf = false)
                            }
                        }
                    }
                } else {
                    flashResidualTorchFrames = 0
                }
            } else if (flashCaptureActive) {
                if (flashLitNow) {
                    val litAwbState = result.get(CaptureResult.CONTROL_AWB_STATE)
                    val litAwbConverged = (litAwbState == CaptureResult.CONTROL_AWB_STATE_CONVERGED ||
                        litAwbState == CaptureResult.CONTROL_AWB_STATE_LOCKED ||
                        litAwbState == null)
                    if (flashWarmupSkipLitFrames > 0) {
                        // Do NOT sample AWB neutral on the first skipped transition frames:
                        // Samsung HALs often still report the stale pre-flash ambient CONVERGED neutral here.
                        flashCapturePrevNeutral = null
                        flashCaptureAwbStableFrames = 0
                        flashWarmupSkipLitFrames -= 1
                        if (flashWarmupSkipLitFrames <= 0) {
                            clearZslRing()
                            val curTs = result.get(CaptureResult.SENSOR_TIMESTAMP) ?: 0L
                            if (curTs > 0L) {
                                flashCaptureMinSensorTs = curTs + 1L
                            }
                        }
                    } else {
                        if (prevNeutral != null && !isDegenerateUnitRgb(prevNeutral)) {
                            val prevN = flashCapturePrevNeutral
                            val wbStable = prevN != null &&
                                abs(prevNeutral[0] - prevN[0]) / max(prevN[0], 1e-4) <= 0.025 &&
                                abs(prevNeutral[2] - prevN[2]) / max(prevN[2], 1e-4) <= 0.025
                            flashCapturePrevNeutral = prevNeutral.clone()
                            if (wbStable && litAwbConverged) {
                                flashCaptureAwbStableFrames += 1
                            } else {
                                flashCaptureAwbStableFrames = 0
                            }
                            if ((litAwbConverged && flashCaptureAwbStableFrames >= 2) ||
                                (flashMeasuredNeutral == null && litAwbConverged)
                            ) {
                                flashCaptureNeutral = prevNeutral.clone()
                                flashCaptureNeutralIsPhysical = lastPreviewNeutralIsPhysical
                                if (prevGains != null && !isDegenerateUnitRgb(prevGains)) {
                                    flashCaptureAwbGains = prevGains.clone()
                                }
                            }
                        }
                        if (flashWarmupWaitFrames > 0) {
                            flashWarmupWaitFrames -= 1
                            if (flashWarmupWaitFrames <= 0) {
                                // If HAL AWB is still actively converging to LED flash color temperature,
                                // extend warmup by up to 4 frames (bounded by 950ms timeout).
                                if (!litAwbConverged && flashWarmupAwbExtraFrames > 0) {
                                    flashWarmupAwbExtraFrames -= 1
                                    flashWarmupWaitFrames = 1
                                } else {
                                    flashWarmupTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
                                    flashWarmupTimeoutRunnable = null
                                    val cb = flashWarmupCallback
                                    flashWarmupCallback = null
                                    cb?.invoke()
                                }
                            }
                        }
                    }
                }
            }
            val sensorTsNow = result.get(CaptureResult.SENSOR_TIMESTAMP) ?: 0L
            val safeBoostNow = postRawBoost.coerceIn(100, 1600)
            if (expNs != null && expNs > 0L && iso != null && iso > 0) {
                if (sensorTsNow > 0L) {
                    previewExpRing[previewExpRingIdx] = PreviewExposureRecord(
                        sensorTs = sensorTsNow,
                        expNs = expNs,
                        iso = iso,
                        boost = safeBoostNow,
                        tag = request.tag as? String,
                    )
                    previewExpRingIdx = (previewExpRingIdx + 1) % previewExpRing.size
                }
            }
            if (spotAeConverging && spotAeWaitingApply && expNs != null && expNs > 0L && iso != null && iso > 0) {
                val expectedTag = spotAeExpectedTag
                val tagMatched = expectedTag != null && request.tag == expectedTag
                var expStableWithPrev = false
                var isoStableWithPrev = false
                if (tagMatched) {
                    spotAeTagMatchedFrames += 1
                    expStableWithPrev = spotAeTagLastExpNs > 0L &&
                        abs(expNs - spotAeTagLastExpNs).toDouble() / spotAeTagLastExpNs.toDouble() <= 0.05
                    isoStableWithPrev = spotAeTagLastIso > 0 &&
                        abs(iso - spotAeTagLastIso).toDouble() / spotAeTagLastIso.toDouble() <= 0.05
                    // Detect silent HAL preview shutter clamp under AE_MODE_OFF only after >=3 matched frames
                    // with a stable clamped exposure so transition frames never falsely cap subsequent taps.
                    if (spotAeTagMatchedFrames >= 3 &&
                        expStableWithPrev &&
                        spotAeCmdExpNs > 33_333_333L &&
                        expNs < (spotAeCmdExpNs * 0.85).roundToLong()
                    ) {
                        spotAeHalPreviewMaxExpNs = min(spotAeHalPreviewMaxExpNs, expNs.coerceAtLeast(16_666_666L))
                    }
                    spotAeTagLastExpNs = expNs
                    spotAeTagLastIso = iso
                }
                // Preview YUV luminance is governed by analog exposure (expNs * iso);
                // CONTROL_POST_RAW_SENSITIVITY_BOOST only affects RAW capture, not YUV preview.
                val actualProd = expNs.toDouble() * iso.toDouble()
                val cmdProd = spotAeCmdExpNs.toDouble() * spotAeCmdIso.toDouble()
                val prodOk = cmdProd > 0.0 && abs(actualProd - cmdProd) / cmdProd <= 0.14
                // Round 209: do NOT release on frame 2 before sensor exposure applies; require prodOk,
                // >=4 stable matched frames (true HAL clamp), or timeout.
                val stableClamped = spotAeTagMatchedFrames >= 4 && expStableWithPrev && isoStableWithPrev
                val applyWaitLimitMs = max(320L, (spotAeCmdExpNs / 1_000_000L) * 3L + 150L)
                val timedOut = (System.currentTimeMillis() - spotAeApplySubmittedMs) >= applyWaitLimitMs
                if (tagMatched && (prodOk || stableClamped)) {
                    spotAeActualExpNs = expNs
                    spotAeActualIso = iso
                    spotAeActualBoost = safeBoostNow
                    spotAeWaitingApply = false
                    spotAeConfirmedTs = sensorTsNow
                } else if (timedOut) {
                    // Never overwrite spotAeActual* with a stale pre-step frame (e.g. bright-spot dark lock)
                    // on timeout; advance with the commanded exposure so lock never snaps back.
                    spotAeActualExpNs = spotAeCmdExpNs
                    spotAeActualIso = spotAeCmdIso
                    spotAeActualBoost = spotAeCmdBoost
                    spotAeWaitingApply = false
                    spotAeConfirmedTs = sensorTsNow
                }
            }
            if ((manualShutterNs != null || manualIso != null) && priorityAeWaitingApply && expNs != null && expNs > 0L && iso != null && iso > 0) {
                val expectedTag = priorityAeExpectedTag
                val tagMatched = expectedTag != null && request.tag == expectedTag
                var expStableWithPrev = false
                var isoStableWithPrev = false
                if (tagMatched) {
                    priorityAeTagMatchedFrames += 1
                    expStableWithPrev = priorityAeTagLastExpNs > 0L &&
                        abs(expNs - priorityAeTagLastExpNs).toDouble() / priorityAeTagLastExpNs.toDouble() <= 0.05
                    isoStableWithPrev = priorityAeTagLastIso > 0 &&
                        abs(iso - priorityAeTagLastIso).toDouble() / priorityAeTagLastIso.toDouble() <= 0.05
                    if (priorityAeTagMatchedFrames >= 3 &&
                        expStableWithPrev &&
                        priorityAeCmdExpNs > 33_333_333L &&
                        expNs < (priorityAeCmdExpNs * 0.85).roundToLong()
                    ) {
                        spotAeHalPreviewMaxExpNs = min(spotAeHalPreviewMaxExpNs, expNs.coerceAtLeast(16_666_666L))
                    }
                    priorityAeTagLastExpNs = expNs
                    priorityAeTagLastIso = iso
                }
                val actualProd = expNs.toDouble() * iso.toDouble()
                val cmdProd = priorityAeCmdExpNs.toDouble() * priorityAeCmdIso.toDouble()
                val prodOk = cmdProd > 0.0 && abs(actualProd - cmdProd) / cmdProd <= 0.14
                val stableClamped = priorityAeTagMatchedFrames >= 4 && expStableWithPrev && isoStableWithPrev
                val applyWaitLimitMs = max(320L, (priorityAeCmdExpNs / 1_000_000L) * 3L + 150L)
                val timedOut = (System.currentTimeMillis() - priorityAeApplySubmittedMs) >= applyWaitLimitMs
                if ((tagMatched && (prodOk || stableClamped)) || timedOut) {
                    priorityAeWaitingApply = false
                    priorityAeConfirmedTs = sensorTsNow
                }
            }
            if (manualShutterNs == null && manualIso == null && !capturingNow.get() && !hdrBurstWaiting.get()) {
                if (expNs != null && expNs > 0L) lastAeExposureNs = expNs
                if (iso != null && iso > 0) lastAeIso = iso
                lastAePostRawBoost = safeBoostNow
                if (expNs != null && expNs > 0L && iso != null && iso > 0) {
                    lastAeHasTelemetry = true
                    if (lockMode == AfAeLockMode.AUTO &&
                        !spotAeConverging &&
                        !flashCaptureActive &&
                        flashPrepState == FlashPrepState.OFF
                    ) {
                        lastAutoAeExposureNs = expNs
                        lastAutoAeIso = iso
                        lastAutoAePostRawBoost = safeBoostNow
                        lastAutoAeHasTelemetry = true
                    }
                }
                if (remeterPending) {
                    val elapsedRemeterMs = System.currentTimeMillis() - remeterStartMs
                    if (elapsedRemeterMs >= 240L && expNs != null && expNs > 0L && iso != null && iso > 0) {
                        val aeState = result.get(CaptureResult.CONTROL_AE_STATE)
                        val expStable = remeterLastExpNs > 0L &&
                            abs(expNs - remeterLastExpNs).toDouble() / remeterLastExpNs.toDouble() <= 0.05
                        val isoStable = remeterLastIso > 0 &&
                            abs(iso - remeterLastIso).toDouble() / remeterLastIso.toDouble() <= 0.05
                        remeterLastExpNs = expNs
                        remeterLastIso = iso
                        if (expStable && isoStable) {
                            remeterStableFrames += 1
                        } else {
                            remeterStableFrames = 0
                        }
                        if (aeState == CameraMetadata.CONTROL_AE_STATE_CONVERGED || remeterStableFrames >= 2) {
                            completeRemeterAndLock()
                        }
                    }
                }
            }
            val mShutterNow = manualShutterNs
            val mIsoNow = manualIso
            val effectiveExp = when {
                mShutterNow != null && mShutterNow > 0L -> mShutterNow
                mIsoNow != null && mIsoNow > 0 -> priorityAeSolvedCaptureExpNs.takeIf { it > 0L }
                    ?: autoCompensatedShutterNs.roundToLong().coerceAtLeast(1_000L)
                expNs != null && expNs > 0L -> expNs
                else -> lastAeExposureNs
            }
            val effectiveIso = when {
                mIsoNow != null && mIsoNow > 0 -> mIsoNow
                mShutterNow != null && mShutterNow > 0L -> priorityAeSolvedTotalIso.takeIf { it > 0 }
                    ?: autoCompensatedTotalIso.roundToInt().coerceAtLeast(1)
                iso != null && iso > 0 -> ((iso.toDouble() * postRawBoost.coerceIn(100, 1600)) / 100.0).roundToInt().coerceAtLeast(1)
                else -> ((lastAeIso.toDouble() * lastAePostRawBoost.coerceIn(100, 1600)) / 100.0).roundToInt().coerceAtLeast(1)
            }
            val curMeterStatus = if (mShutterNow != null || mIsoNow != null) priorityAeMeterStatus else "ok"
            val curMeterDeltaEv = if (mShutterNow != null || mIsoNow != null) priorityAeMeterDeltaEv else 0.0
            val now = System.currentTimeMillis()
            val expChanged = lastPushedExposureNs == 0L ||
                abs(effectiveExp - lastPushedExposureNs).toDouble() / max(lastPushedExposureNs, 1L) > 0.03
            val isoChanged = lastPushedIso == 0 ||
                abs(effectiveIso - lastPushedIso).toDouble() / max(lastPushedIso, 1) > 0.04
            val meterChanged = curMeterStatus != lastPushedMeterStatus ||
                abs(curMeterDeltaEv - lastPushedMeterDeltaEv) >= 0.15
            if (effectiveExp > 0L &&
                (now - lastTelemetryPushMs >= 180L) &&
                (expChanged || isoChanged || meterChanged)
            ) {
                lastTelemetryPushMs = now
                lastPushedExposureNs = effectiveExp
                lastPushedIso = effectiveIso
                lastPushedMeterStatus = curMeterStatus
                lastPushedMeterDeltaEv = curMeterDeltaEv
                activity.runOnUiThread {
                    try {
                        channel.invokeMethod(
                            "onExposureTelemetry",
                            mapOf(
                                "exposureNs" to effectiveExp,
                                "iso" to effectiveIso,
                                "meterStatus" to curMeterStatus,
                                "meterDeltaEv" to curMeterDeltaEv,
                            ),
                        )
                    } catch (_: Exception) {
                    }
                }
            }
        }
    }

    private fun normalizedToSensorRect(
        nx: Double,
        ny: Double,
        isAe: Boolean = false,
        halfFracOverride: Double? = null,
        weight: Int = MeteringRectangle.METERING_WEIGHT_MAX,
    ): MeteringRectangle? {
        val activeRect: Rect = activeChars?.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) ?: return null
        val zoom = (if (previewBoundToPhysical) 1.0f else (activeZoomRatio ?: 1.0f)).coerceAtLeast(1.0f).toDouble()
        val cropW = (activeRect.width() / zoom).roundToInt().coerceIn(64, activeRect.width())
        val cropH = (activeRect.height() / zoom).roundToInt().coerceIn(64, activeRect.height())
        val cropLeft = (activeRect.width() - cropW) / 2
        val cropTop = (activeRect.height() - cropH) / 2
        // Map portrait-displayed normalized (nx, ny) to visible zoomed sensor coords based on sensorOrientation
        val (sx, sy) = when (sensorOrientation) {
            90 -> Pair(ny, 1.0 - nx)
            270 -> Pair(1.0 - ny, nx)
            180 -> Pair(1.0 - nx, 1.0 - ny)
            else -> Pair(nx, ny)
        }
        val cx = cropLeft + (sx.coerceIn(0.0, 1.0) * cropW).roundToInt()
        val cy = cropTop + (sy.coerceIn(0.0, 1.0) * cropH).roundToInt()
        val halfFrac = halfFracOverride ?: if (isAe) 0.055 else 0.075
        val halfW = (cropW * halfFrac).roundToInt().coerceAtLeast(48)
        val halfH = (cropH * halfFrac).roundToInt().coerceAtLeast(48)
        val left = (cx - halfW).coerceIn(cropLeft, max(cropLeft, cropLeft + cropW - halfW * 2))
        val top = (cy - halfH).coerceIn(cropTop, max(cropTop, cropTop + cropH - halfH * 2))
        val right = (left + halfW * 2).coerceAtMost(cropLeft + cropW)
        val bottom = (top + halfH * 2).coerceAtMost(cropTop + cropH)
        return MeteringRectangle(
            Rect(left, top, right, bottom),
            weight.coerceIn(MeteringRectangle.METERING_WEIGHT_MIN, MeteringRectangle.METERING_WEIGHT_MAX),
        )
    }

    private fun activeMaxAeRegions(): Int {
        return (activeChars ?: activeStillChars)
            ?.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE)
            ?: 0
    }

    private fun activeAeMeteringStrategyLabel(maxRegions: Int = activeMaxAeRegions()): String {
        return if (maxRegions >= 1) "uniformAvg(0.15)" else "unsupported"
    }

    /**
     * Builds tap-to-meter AE region (Round 196):
     * Single uniform-weight average rectangle with halfFrac = 0.150 (matching UI metering ring).
     */
    private fun buildAeMeteringRegions(nx: Double, ny: Double): Array<MeteringRectangle>? {
        val maxRegions = activeMaxAeRegions()
        if (maxRegions < 1) return null
        return normalizedToSensorRect(
            nx,
            ny,
            isAe = true,
            halfFracOverride = 0.150,
            weight = MeteringRectangle.METERING_WEIGHT_MAX,
        )?.let { arrayOf(it) }
    }

    fun setExposureCompensation(steps: Int) {
        cameraHandler?.post {
            val prevSteps = evSteps
            evSteps = steps
            if ((manualShutterNs != null) xor (manualIso != null)) {
                recomputeLinkedManualValues()
                priorityAeHoldUntilMs = 0L
                priorityAeLastStepMs = 0L
                priorityAeWaitingApply = false
                priorityAeConfirmedTs = 0L
                if (!isZslRingActive()) {
                    clearZslRing()
                }
            } else if (autoDarkSlowShutterActive && steps != prevSteps && manualShutterNs == null && manualIso == null) {
                val chars = activeStillChars ?: activeChars
                val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
                val deltaFactor = 2.0.pow((steps - prevSteps).toDouble() * evStep)
                val curTotalIso = autoDarkIso.toDouble() * (autoDarkBoost.coerceIn(100, 1600) / 100.0)
                val newProd = (autoDarkShutterNs.toDouble() * curTotalIso * deltaFactor).coerceAtLeast(1.0)
                val exitProdThreshold = 33_333_333.0 * 340.0
                if (newProd <= exitProdThreshold) {
                    clearAutoDarkSlowShutter()
                } else {
                    val (effMinNs, effMaxNs) = resolveEffectiveExposureRange()
                    val darkMaxNs = min(effMaxNs, 100_000_000L).coerceAtLeast(effMinNs)
                    val isoRange = chars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                    val hwIsoMin = (isoRange?.lower ?: 50).coerceAtLeast(10)
                    val hwIsoMax = (isoRange?.upper ?: 3200).coerceAtLeast(hwIsoMin)
                    val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        chars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                    } else null
                    val minBoost = (boostRange?.lower ?: 100).coerceAtLeast(100)
                    val maxBoost = (boostRange?.upper ?: 100).coerceAtLeast(minBoost)
                    val targetExpRaw = (newProd / hwIsoMin.toDouble()).roundToLong().coerceIn(effMinNs, darkMaxNs)
                    val snappedExp = snapShutterForAntibanding(targetExpRaw, effMinNs, darkMaxNs).coerceIn(effMinNs, darkMaxNs)
                    val neededTotalIso = (newProd / snappedExp.toDouble()).coerceAtLeast(hwIsoMin.toDouble())
                    val nextIso = neededTotalIso.roundToInt().coerceIn(hwIsoMin, hwIsoMax)
                    val nextBoost = if (nextIso > 0 && neededTotalIso > nextIso.toDouble() * 1.02) {
                        ((neededTotalIso / nextIso.toDouble()) * 100.0).roundToInt().coerceIn(minBoost, maxBoost)
                    } else {
                        minBoost
                    }
                    autoDarkShutterNs = snappedExp
                    autoDarkIso = nextIso
                    autoDarkBoost = nextBoost
                    lastAutoDarkAdjustMs = System.currentTimeMillis()
                    autoDarkLastDir = 0
                    autoDarkLastDirMs = 0L
                    autoDarkHoldUntilMs = 0L
                    autoDarkHoldRefY = 0.0
                }
            }
            updateRepeatingPreview(triggerAf = false)
        }
    }

    fun setManualShutter(exposureNs: Long?) {
        pendingManualShutterNs = if (exposureNs != null && exposureNs > 0L) exposureNs else null
        hasPendingManualShutter = true
        val h = cameraHandler ?: return
        h.removeCallbacks(applyManualShutterRunnable)
        h.post(applyManualShutterRunnable)
    }

    fun setManualIso(iso: Int?) {
        pendingManualIso = if (iso != null && iso > 0) iso else null
        hasPendingManualIso = true
        val h = cameraHandler ?: return
        h.removeCallbacks(applyManualIsoRunnable)
        h.post(applyManualIsoRunnable)
    }

    private fun captureCurrentPreviewSeedLocked(): Triple<Boolean, Long, Pair<Int, Int>> {
        val wasActiveSpotManual = spotAeConverging && spotAeManualOverrideActive &&
            (spotAeActualExpNs > 0L || spotAeCmdExpNs > 0L) &&
            (spotAeActualIso > 0 || spotAeCmdIso > 0)
        val wasManualHold = lockedAeHoldActive && lockedAeUseManualHold && lockedAeExposureNs > 0L && lockedAeIso > 0
        val wasAutoDark = autoDarkSlowShutterActive && autoDarkShutterNs > 0L && autoDarkIso > 0
        return when {
            wasActiveSpotManual -> {
                val exp = spotAeActualExpNs.takeIf { it > 0L } ?: spotAeCmdExpNs
                val iso = spotAeActualIso.takeIf { it > 0 } ?: spotAeCmdIso
                val boost = (if (spotAeActualExpNs > 0L) spotAeActualBoost else spotAeCmdBoost).coerceIn(100, 1600)
                Triple(true, exp, Pair(iso, boost))
            }
            wasManualHold -> Triple(true, lockedAeExposureNs, Pair(lockedAeIso, lockedAePostRawBoost.coerceIn(100, 1600)))
            wasAutoDark -> Triple(true, autoDarkShutterNs, Pair(autoDarkIso, autoDarkBoost.coerceIn(100, 1600)))
            else -> Triple(
                false,
                lastAeExposureNs.takeIf { it > 0L } ?: 16_666_666L,
                Pair(lastAeIso.takeIf { it > 0 } ?: 100, lastAePostRawBoost.coerceIn(100, 1600)),
            )
        }
    }

    fun tapFocusMeter(nx: Double, ny: Double) {
        cameraHandler?.post {
            val (wasManualPreview, seedExp, seedIsoBoost) = captureCurrentPreviewSeedLocked()
            cancelSplitAeRelock()
            clearLockedAeSnapshot()
            clearAutoDarkSlowShutter()
            tapLockChangeStreak = 0
            afRegion = normalizedToSensorRect(nx, ny, isAe = false)
            if (manualShutterNs != null || manualIso != null) {
                // Round 207: in Tv/Av mode, tap both refocuses and aims the continuous 0.150 spot meter at (nx, ny).
                lockMode = AfAeLockMode.TAP_TEMPORARY
                tapLockTimestampMs = System.currentTimeMillis()
                lockedLumaGrid = null
                priorityAeSpotActive = true
                priorityAeSpotX = nx.coerceIn(0.01, 0.99)
                priorityAeSpotY = ny.coerceIn(0.01, 0.99)
                priorityAePermanentConverging = false
                priorityAeContinuousDrag = false
                priorityAePermanentSteps = 0
                priorityAePermanentStartMs = 0L
                priorityAeHoldUntilMs = 0L
                priorityAeLastStepMs = 0L
                priorityAeWaitingApply = false
                resetTapMotionUnlockState(armDelayMs = 320L)
                updateRepeatingPreview(triggerAf = true)
            } else {
                aeRegions = buildAeMeteringRegions(nx, ny)
                lockMode = AfAeLockMode.TAP_TEMPORARY
                tapLockTimestampMs = System.currentTimeMillis()
                lockedLumaGrid = null
                resetTapMotionUnlockState(armDelayMs = 320L)
                startAmbientSpotAeLocked(
                    nx = nx,
                    ny = ny,
                    permanent = false,
                    triggerAf = true,
                    startInManualHold = wasManualPreview,
                    seedExpNs = seedExp,
                    seedIso = seedIsoBoost.first,
                    seedBoost = seedIsoBoost.second,
                )
            }
        }
    }

    fun longPressLockAfAe(nx: Double, ny: Double) {
        cameraHandler?.post {
            val (wasManualPreview, seedExp, seedIsoBoost) = captureCurrentPreviewSeedLocked()
            cancelSplitAeRelock()
            clearLockedAeSnapshot()
            clearAutoDarkSlowShutter()
            tapLockChangeStreak = 0
            resetTapMotionUnlockState()
            afRegion = normalizedToSensorRect(nx, ny, isAe = false)
            lockMode = AfAeLockMode.PERMANENT
            lockedLumaGrid = null
            if (manualShutterNs != null || manualIso != null) {
                val isPriorityAuto = (manualShutterNs != null) != (manualIso != null)
                if (isPriorityAuto) {
                    // Round 208: in Tv/Av mode, long-press aims the spot meter at (nx, ny) and runs
                    // a bounded convergence pass before locking exposure permanently.
                    priorityAeSpotActive = true
                    priorityAeSpotX = nx.coerceIn(0.01, 0.99)
                    priorityAeSpotY = ny.coerceIn(0.01, 0.99)
                    priorityAePermanentConverging = true
                    priorityAeContinuousDrag = false
                    priorityAePermanentSteps = 0
                    priorityAePermanentStartMs = System.currentTimeMillis()
                    priorityAeHoldUntilMs = 0L
                    priorityAeLastStepMs = 0L
                    priorityAeWaitingApply = false
                } else {
                    // Full Manual (M): lock AF only without altering exposure.
                    priorityAePermanentConverging = false
                    priorityAeContinuousDrag = false
                }
                updateRepeatingPreview(triggerAf = true)
            } else {
                aeRegions = buildAeMeteringRegions(nx, ny)
                startAmbientSpotAeLocked(
                    nx = nx,
                    ny = ny,
                    permanent = true,
                    triggerAf = true,
                    startInManualHold = wasManualPreview,
                    seedExpNs = seedExp,
                    seedIso = seedIsoBoost.first,
                    seedBoost = seedIsoBoost.second,
                )
            }
        }
    }

    fun setSplitAeRegion(nx: Double, ny: Double, dragging: Boolean = false) {
        cameraHandler?.post {
            if (manualShutterNs != null || manualIso != null) {
                val isPriorityAuto = (manualShutterNs != null) != (manualIso != null)
                val wasConverging = priorityAePermanentConverging
                lockMode = AfAeLockMode.PERMANENT
                priorityAeSpotActive = true
                priorityAeSpotX = nx.coerceIn(0.01, 0.99)
                priorityAeSpotY = ny.coerceIn(0.01, 0.99)
                // Round 209: reset anti-hunting direction memory and hold window on split-AE move
                // so dragging across bright/dark regions never triggers a 700ms freeze or halved step.
                priorityAeLastDir = 0
                priorityAeLastDirMs = 0L
                priorityAeHoldUntilMs = 0L
                if (isPriorityAuto) {
                    priorityAePermanentConverging = true
                    priorityAeContinuousDrag = dragging
                    priorityAePermanentStartMs = System.currentTimeMillis()
                    if (!wasConverging) {
                        priorityAePermanentSteps = 0
                        priorityAeWaitingApply = false
                        priorityAeConfirmedTs = 0L
                        priorityAeLastStepMs = 0L
                    } else {
                        if (!dragging) {
                            priorityAePermanentSteps = 0
                        }
                        if (!priorityAeWaitingApply) {
                            priorityAeLastStepMs = 0L
                        }
                    }
                } else {
                    priorityAePermanentConverging = false
                    priorityAeContinuousDrag = false
                    priorityAeWaitingApply = false
                    priorityAeLastStepMs = 0L
                }
                return@post
            }
            val targetX = nx.coerceIn(0.01, 0.99)
            val targetY = ny.coerceIn(0.01, 0.99)
            aeRegions = buildAeMeteringRegions(targetX, targetY)
            lockMode = AfAeLockMode.PERMANENT
            // Round 195 / 209: while a spot-AE servo session is already active, update target coordinates
            // in-place without clearing spotAeConfirmedTs / spotAeWaitingApply or bouncing to AE_MODE_ON.
            if (spotAeConverging && !spotAeForFlash) {
                spotAeTargetX = targetX
                spotAeTargetY = targetY
                spotAePermanent = true
                spotAeContinuousDrag = dragging
                val seq = spotAeSessionSeq
                spotAeTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
                if (!dragging) {
                    spotAeSteps = 0
                    spotAeStartMs = System.currentTimeMillis()
                }
                val timeout = Runnable { finishSpotAeConvergenceLocked(seq) }
                spotAeTimeoutRunnable = timeout
                cameraHandler?.postDelayed(timeout, if (dragging) 2500L else 2200L)
                return@post
            }
            val (wasManualPreview, seedExp, seedIsoBoost) = captureCurrentPreviewSeedLocked()
            cancelSplitAeRelock()
            clearLockedAeSnapshot()
            clearAutoDarkSlowShutter()
            tapLockChangeStreak = 0
            resetTapMotionUnlockState()
            aeRegions = buildAeMeteringRegions(targetX, targetY)
            lockMode = AfAeLockMode.PERMANENT
            startAmbientSpotAeLocked(
                nx = targetX,
                ny = targetY,
                permanent = true,
                triggerAf = false,
                startInManualHold = wasManualPreview,
                seedExpNs = seedExp,
                seedIso = seedIsoBoost.first,
                seedBoost = seedIsoBoost.second,
                continuousDrag = dragging,
            )
        }
    }

    /**
     * Updates only the locked AF region in permanent lock mode without disturbing
     * the currently locked AE exposure or metering region (Round 196).
     */
    fun setSplitAfRegion(nx: Double, ny: Double) {
        cameraHandler?.post {
            val targetX = nx.coerceIn(0.01, 0.99)
            val targetY = ny.coerceIn(0.01, 0.99)
            afRegion = normalizedToSensorRect(targetX, targetY, isAe = false)
            lockMode = AfAeLockMode.PERMANENT
            updateRepeatingPreview(triggerAf = true)
        }
    }

    private fun cancelSpotAeConvergence() {
        spotAeTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        spotAeTimeoutRunnable = null
        spotAeSessionSeq += 1L
        spotAeConverging = false
        spotAeContinuousDrag = false
        spotAeManualOverrideActive = false
        spotAeForFlash = false
        spotAeFlashPendingStart = false
        spotAeWaitingApply = false
        spotAeConfirmedTs = 0L
        spotAeSteps = 0
        spotAeActualExpNs = 0L
        spotAeActualIso = 0
        spotAeActualBoost = 100
        spotAeExpectedTag = null
        spotAeTagMatchedFrames = 0
        spotAeTagLastExpNs = 0L
        spotAeTagLastIso = 0
    }

    private fun cancelSplitAeRelock() {
        splitAeRelockRunnable?.let { cameraHandler?.removeCallbacks(it) }
        splitAeRelockRunnable = null
        remeterPending = false
        remeterStableFrames = 0
        remeterLastExpNs = 0L
        remeterLastIso = 0
        cancelSpotAeConvergence()
    }

    private fun completeRemeterAndLock() {
        if (!remeterPending) return
        val permanent = remeterPermanent
        cancelSplitAeRelock()
        if ((permanent && lockMode == AfAeLockMode.PERMANENT) ||
            (!permanent && lockMode == AfAeLockMode.TAP_TEMPORARY)
        ) {
            if (manualShutterNs == null && manualIso == null && lastAeHasTelemetry) {
                latchLockedAeSnapshot(useManualHold = false)
            }
            updateRepeatingPreview(triggerAf = false)
        }
    }

    private fun remeterAndLock(permanent: Boolean, triggerAf: Boolean = true) {
        val device = cameraDevice ?: return
        val session = captureSession ?: return
        val pSurf = previewSurface ?: return
        val subSurf = subPreviewReader?.surface
        clearLockedAeSnapshot()
        clearAutoDarkSlowShutter()
        try {
            val req = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
            req.addTarget(pSurf)
            if (subSurf != null) req.addTarget(subSurf)
            if (isZslRingActive()) {
                stillReader?.surface?.let { sSurf ->
                    if (sSurf.isValid) {
                        req.addTarget(sSurf)
                    }
                }
            }
            applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
            applyExposureAndAfToBuilder(req)
            if (manualShutterNs == null && manualIso == null) {
                req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
                req.set(CaptureRequest.CONTROL_AE_LOCK, false)
            }
            if (triggerAf) {
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START)
                session.capture(req.build(), previewCaptureCallback, cameraHandler)
                req.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
            }
            session.setRepeatingRequest(req.build(), previewCaptureCallback, cameraHandler)

            remeterPermanent = permanent
            remeterStartMs = System.currentTimeMillis()
            remeterStableFrames = 0
            remeterLastExpNs = 0L
            remeterLastIso = 0
            remeterPending = true
            val relock = Runnable { completeRemeterAndLock() }
            splitAeRelockRunnable = relock
            cameraHandler?.postDelayed(relock, 550L)
        } catch (_: Exception) {
        }
    }

    private fun resolveAntibandingHalfPeriodNs(): Long {
        return when (antibandingMode) {
            "50hz" -> 10_000_000L
            "60hz" -> 8_333_333L
            "off" -> 0L
            else -> 10_000_000L
        }
    }

    private fun snapExposureAntibanding(rawExpNs: Long, minExpNs: Long, maxExpNs: Long): Long {
        val clamped = rawExpNs.coerceIn(minExpNs, maxExpNs)
        val halfPeriodNs = resolveAntibandingHalfPeriodNs()
        if (halfPeriodNs <= 0L || clamped < halfPeriodNs) return clamped
        val mult = max(1L, (clamped.toDouble() / halfPeriodNs.toDouble()).roundToLong())
        var snapped = mult * halfPeriodNs
        if (snapped > maxExpNs) {
            val floorMult = maxExpNs / halfPeriodNs
            if (floorMult >= 1L) {
                snapped = floorMult * halfPeriodNs
            }
        }
        return snapped.coerceIn(minExpNs, maxExpNs)
    }

    private fun lookupPreviewExposureRecordLocked(imgTs: Long): PreviewExposureRecord? {
        if (imgTs <= 0L) return null
        var best: PreviewExposureRecord? = null
        var bestDiff = Long.MAX_VALUE
        for (rec in previewExpRing) {
            if (rec == null) continue
            if (rec.sensorTs == imgTs) return rec
            val diff = abs(rec.sensorTs - imgTs)
            if (diff < bestDiff && diff <= 2_000_000L) {
                bestDiff = diff
                best = rec
            }
        }
        return best
    }

    private fun solveSpotExposure(
        targetProd: Double,
        maxExpCapNs: Long,
        minExpFloorNs: Long = 0L,
        snapAntibanding: Boolean = true,
    ): Triple<Long, Int, Int> {
        val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
        val (effIsoMin, effIsoMaxTotal) = resolveEffectiveIsoRange()
        val sensorChars = activeStillChars ?: activeChars
        val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            sensorChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                ?: activeChars?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
        } else null
        val hwIsoMin = (isoRange?.lower ?: effIsoMin).coerceAtLeast(10)
        val hwIsoMax = (isoRange?.upper ?: effIsoMaxTotal).coerceAtLeast(hwIsoMin)
        val effectiveMaxExp = min(min(effExpMaxNs, maxExpCapNs), spotAeHalPreviewMaxExpNs).coerceAtLeast(effExpMinNs)
        val preview30fpsCap = min(33_333_333L, effectiveMaxExp).coerceAtLeast(effExpMinNs)
        val expFloor = min(minExpFloorNs, effectiveMaxExp).coerceAtLeast(effExpMinNs)

        // Program curve designed for reliable Camera2 preview AE_MODE_OFF behavior:
        // 1. Bright/normal/indoor/moderate-dark scenes: stay within <= 33.3ms (30fps fluid, zero HAL
        //    preview-FPS shutter clamping) using hwIsoMin first, then raising full analog ISO up to hwIsoMax.
        // 2. Very dark scenes (> 33.3ms * hwIsoMax): extend shutter smoothly up to effectiveMaxExp
        //    (respecting any detected HAL preview clamp), then add postRawBoost if still needed.
        // 3. When brightening from an existing slow shutter (>33.3ms), preserve expFloor so shutter
        //    never snaps down before ISO ramps up (which causes a 1-frame dark flash).
        val rawExpBase: Long = when {
            targetProd <= preview30fpsCap.toDouble() * hwIsoMax.toDouble() -> {
                (targetProd / hwIsoMin.toDouble()).roundToLong().coerceIn(effExpMinNs, preview30fpsCap)
            }
            targetProd <= effectiveMaxExp.toDouble() * hwIsoMax.toDouble() -> {
                (targetProd / hwIsoMax.toDouble()).roundToLong().coerceIn(preview30fpsCap, effectiveMaxExp)
            }
            else -> {
                effectiveMaxExp
            }
        }
        val rawExp = max(rawExpBase, expFloor).coerceIn(effExpMinNs, effectiveMaxExp)
        val nextExp = if (snapAntibanding) snapExposureAntibanding(rawExp, expFloor, effectiveMaxExp) else rawExp.coerceIn(expFloor, effectiveMaxExp)
        val neededTotalIso = (targetProd / nextExp.toDouble()).roundToInt().coerceIn(effIsoMin, effIsoMaxTotal)
        val nextIso = neededTotalIso.coerceIn(hwIsoMin, hwIsoMax)
        val nextBoost = if (neededTotalIso > nextIso && nextIso > 0) {
            val rawB = ((neededTotalIso.toDouble() / nextIso.toDouble()) * 100.0).roundToInt()
            if (boostRange != null) rawB.coerceIn(boostRange.lower, boostRange.upper) else rawB.coerceIn(100, 1600)
        } else {
            100
        }
        return Triple(nextExp, nextIso, nextBoost)
    }

    private fun startAmbientSpotAeLocked(
        nx: Double,
        ny: Double,
        permanent: Boolean,
        triggerAf: Boolean,
        startInManualHold: Boolean,
        seedExpNs: Long,
        seedIso: Int,
        seedBoost: Int,
        continuousDrag: Boolean = false,
    ) {
        spotAeTargetX = nx.coerceIn(0.01, 0.99)
        spotAeTargetY = ny.coerceIn(0.01, 0.99)
        spotAePermanent = permanent
        spotAeForFlash = false
        spotAeFlashPendingStart = false
        beginSpotAeLoopLocked(
            seedExpNs = seedExpNs,
            seedIso = seedIso,
            seedBoost = seedBoost,
            forFlash = false,
            triggerAf = triggerAf,
            startInManualHold = startInManualHold,
            continuousDrag = continuousDrag,
        )
    }

    private fun beginSpotAeLoopLocked(
        seedExpNs: Long,
        seedIso: Int,
        seedBoost: Int,
        forFlash: Boolean,
        triggerAf: Boolean,
        startInManualHold: Boolean = forFlash,
        continuousDrag: Boolean = false,
    ) {
        spotAeTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        spotAeTimeoutRunnable = null
        val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
        val (effIsoMin, effIsoMaxTotal) = resolveEffectiveIsoRange()
        spotAeCmdExpNs = seedExpNs.coerceIn(effExpMinNs, effExpMaxNs)
        spotAeCmdIso = seedIso.coerceIn(effIsoMin, effIsoMaxTotal)
        spotAeCmdBoost = seedBoost.coerceIn(100, 1600)
        spotAeActualExpNs = spotAeCmdExpNs
        spotAeActualIso = spotAeCmdIso
        spotAeActualBoost = spotAeCmdBoost
        spotAeSessionSeq += 1L
        val seq = spotAeSessionSeq
        spotAeExpectedTag = null
        spotAeTagMatchedFrames = 0
        spotAeTagLastExpNs = 0L
        spotAeTagLastIso = 0
        spotAeForFlash = forFlash
        spotAeContinuousDrag = continuousDrag && !forFlash
        // Do NOT switch AE_MODE_ON -> AE_MODE_OFF on step 0 before sampling the first frame;
        // staying in AE_MODE_ON + AE_LOCK until step 1 eliminates the 1-frame dark flash on shadow taps.
        spotAeManualOverrideActive = startInManualHold
        spotAeSteps = 0
        spotAeStartMs = System.currentTimeMillis()
        spotAeWaitingApply = false
        spotAeConfirmedTs = 0L
        spotAeConverging = true
        updateRepeatingPreview(triggerAf = triggerAf)
        val timeout = Runnable { finishSpotAeConvergenceLocked(seq) }
        spotAeTimeoutRunnable = timeout
        val timeoutMs = when {
            forFlash -> 1400L
            spotAeContinuousDrag -> 2500L
            else -> 2200L
        }
        cameraHandler?.postDelayed(timeout, timeoutMs)
    }

    private fun finishSpotAeConvergenceLocked(expectedSeq: Long = spotAeSessionSeq) {
        if (expectedSeq != spotAeSessionSeq || !spotAeConverging) return
        spotAeTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        spotAeTimeoutRunnable = null
        val forFlash = spotAeForFlash
        val permanent = spotAePermanent
        val wasWaitingApply = spotAeWaitingApply
        val usedManualOverride = spotAeManualOverrideActive
        spotAeConverging = false
        spotAeContinuousDrag = false
        spotAeManualOverrideActive = false
        spotAeWaitingApply = false
        spotAeExpectedTag = null
        spotAeTagMatchedFrames = 0
        spotAeTagLastExpNs = 0L
        spotAeTagLastIso = 0
        if (forFlash) {
            return
        }
        if ((permanent && lockMode == AfAeLockMode.PERMANENT) ||
            (!permanent && lockMode == AfAeLockMode.TAP_TEMPORARY)
        ) {
            if (usedManualOverride) {
                // If the final step was confirmed by CaptureResult, lock the confirmed actuals;
                // if we exited via timeout while the final step was still in flight, lock the latest
                // commanded exposure instead of snapping back to an older pre-step value.
                val lockExp = if (!wasWaitingApply && spotAeActualExpNs > 0L) spotAeActualExpNs else spotAeCmdExpNs
                val lockIso = if (!wasWaitingApply && spotAeActualIso > 0) spotAeActualIso else spotAeCmdIso
                val lockBoost = (if (!wasWaitingApply) spotAeActualBoost else spotAeCmdBoost).coerceIn(100, 1600)
                if (manualShutterNs == null && manualIso == null && lockExp > 0L && lockIso > 0) {
                    lockedAeHoldActive = true
                    lockedAeUseManualHold = true
                    lockedAeExposureNs = lockExp
                    lockedAeIso = lockIso
                    lockedAePostRawBoost = lockBoost
                    lockedAeEvSteps = evSteps
                }
            } else if (manualShutterNs == null && manualIso == null && lastAeHasTelemetry) {
                // Already converged on step 0 under AE_MODE_ON; keep native AE_LOCK without switching to AE_MODE_OFF.
                latchLockedAeSnapshot(useManualHold = false)
            }
            if (!permanent && lockMode == AfAeLockMode.TAP_TEMPORARY) {
                // Re-arm IMU baseline right after exposure settles so hand tap jitter doesn't unlock immediately.
                resetTapMotionUnlockState(armDelayMs = 220L)
            }
            updateRepeatingPreview(triggerAf = false)
        }
    }

    /**
     * Uniform circular area average metering (15% short-edge radius / 30% diameter, matching
     * hardware AE halfFrac=0.150 and UI metering ring; equal weight across the circle with
     * bilateral winsorized power mean p=0.35 to prevent pinpoint-like edge jumps).
     */
    private fun sampleSpotLinY(image: Image, tx: Double, ty: Double): Double {
        val w = image.width
        val h = image.height
        if (w <= 0 || h <= 0) return 0.195
        val (uRaw, vRaw) = when (sensorOrientation) {
            90 -> Pair(ty, 1.0 - tx)
            270 -> Pair(1.0 - ty, tx)
            180 -> Pair(1.0 - tx, 1.0 - ty)
            else -> Pair(tx, ty)
        }
        val cx = (uRaw.coerceIn(0.0, 1.0) * (w - 1)).roundToInt()
        val cy = (vRaw.coerceIn(0.0, 1.0) * (h - 1)).roundToInt()
        val rad = max(12, (min(w, h) * 0.150).roundToInt())
        val radSq = (rad * rad).toDouble().coerceAtLeast(1.0)
        val step = max(1, (rad * 2) / 24)
        val yPlane = image.planes[0]
        val yBuf = yPlane.buffer
        val yRowStride = yPlane.rowStride
        val yPixelStride = yPlane.pixelStride
        val yLimit = yBuf.limit()
        val tmLin = lastPreviewTonemapLinLut
        val samples = ArrayList<Pair<Double, Double>>(512)
        var py = max(0, cy - rad)
        val yEnd = min(h - 1, cy + rad)
        val xStart = max(0, cx - rad)
        val xEnd = min(w - 1, cx + rad)
        while (py <= yEnd) {
            val dy = py - cy
            val dySq = (dy * dy).toDouble()
            val rowBase = py * yRowStride
            var px = xStart
            while (px <= xEnd) {
                val dx = px - cx
                val distSq = (dx * dx).toDouble() + dySq
                if (distSq <= radSq) {
                    val idx = rowBase + px * yPixelStride
                    if (idx in 0 until yLimit) {
                        val yVal = yBuf.get(idx).toInt() and 0xFF
                        val rawLin = if (tmLin != null) tmLin[yVal] else srgbToLinLut[yVal]
                        val lin = rawLin.coerceIn(0.002, 0.99)
                        samples.add(Pair(lin, 1.0))
                    }
                }
                px += step
            }
            py += step
        }
        if (samples.isEmpty()) return 0.195
        samples.sortBy { it.first }
        // Bilateral winsorized power mean (p=0.35): trim top 8% speculars and bottom 5% extreme
        // dark outliers so slight ring motion across high-contrast edges changes brightness smoothly.
        val trimHigh = if (samples.size >= 20) (samples.size * 8) / 100 else 0
        val trimLow = if (samples.size >= 20) (samples.size * 5) / 100 else 0
        val p = 0.35
        var sumWPow = 0.0
        var sumW = 0.0
        for (i in trimLow until (samples.size - trimHigh)) {
            val (lin, weight) = samples[i]
            sumWPow += weight * lin.pow(p)
            sumW += weight
        }
        return if (sumW > 1e-6) (sumWPow / sumW).pow(1.0 / p).coerceIn(0.002, 0.99) else 0.195
    }

    private fun stepSpotAeFromSample(seq: Long, imgTs: Long, spotY: Double) {
        cameraHandler?.post {
            if (seq != spotAeSessionSeq || !spotAeConverging || spotAeWaitingApply) return@post
            if (spotAeConfirmedTs > 0L && imgTs > 0L && imgTs < spotAeConfirmedTs) return@post
            val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
            val targetSpotY = (0.195 * 2.0.pow(evSteps.toDouble() * evStep)).coerceIn(0.045, 0.55)
            val isDragging = spotAeContinuousDrag && !spotAeForFlash
            val isClipped = spotY >= 0.88 || spotY <= 0.006
            val rawDeltaEv = when {
                spotY >= 0.88 -> if (isDragging) -1.1 else -1.8
                spotY <= 0.006 -> if (isDragging) 1.0 else 1.6
                else -> ln(targetSpotY / spotY) / ln(2.0)
            }
            if (isDragging) {
                // Hold steadily within deadband during continuous AE drag without locking or exiting.
                if (!isClipped && abs(rawDeltaEv) < 0.08) return@post
            } else {
                val elapsedMs = System.currentTimeMillis() - spotAeStartMs
                val maxMs = if (spotAeForFlash) 1350L else 2200L
                if ((!isClipped && abs(rawDeltaEv) < 0.10) || spotAeSteps >= 10 || elapsedMs >= maxMs) {
                    finishSpotAeConvergenceLocked(seq)
                    return@post
                }
            }
            val stepEv = if (isDragging) {
                if (isClipped) rawDeltaEv.coerceIn(-1.4, 1.3) else (rawDeltaEv * 0.65).coerceIn(-1.25, 1.25)
            } else if (isClipped) {
                rawDeltaEv.coerceIn(-2.0, 1.8)
            } else if (abs(rawDeltaEv) > 1.0) {
                (rawDeltaEv * 0.85).coerceIn(-2.2, 2.0)
            } else {
                (rawDeltaEv * 0.78).coerceIn(-1.8, 1.6)
            }
            // Match the sampled Image timestamp to its exact CaptureResult exposure when available.
            // Use pure analog preview product (expNs * iso) because postRawBoost does not brighten YUV preview.
            val matchedRec = lookupPreviewExposureRecordLocked(imgTs)
            val baseExpNs = matchedRec?.expNs ?: (spotAeActualExpNs.takeIf { it > 0L } ?: spotAeCmdExpNs)
            val baseIso = matchedRec?.iso ?: (spotAeActualIso.takeIf { it > 0 } ?: spotAeCmdIso)
            val frameProd = (baseExpNs.toDouble() * baseIso.toDouble()).coerceAtLeast(1.0)
            var targetProd = (frameProd * 2.0.pow(stepEv)).coerceAtLeast(1.0)

            // Gentle recovery when leaving a dark bright-spot lock on a fresh tap (never during drag):
            // pull halfway in log-space toward Auto-AE baseline to avoid white-flash overshoot.
            if (!spotAeForFlash && !isDragging && spotAeSteps == 0 && spotY <= 0.015 && lastAutoAeHasTelemetry) {
                val autoProd = lastAutoAeExposureNs.toDouble() * lastAutoAeIso.toDouble()
                if (autoProd > frameProd * 2.0) {
                    val halfPull = sqrt(frameProd * autoProd)
                    targetProd = max(targetProd, halfPull)
                }
            }

            val sensorChars = activeStillChars ?: activeChars
            val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
            val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            val hwIsoMax = (isoRange?.upper ?: 3200).coerceAtLeast(50)
            val effectiveMaxExp = min(min(effExpMaxNs, 100_000_000L), spotAeHalPreviewMaxExpNs).coerceAtLeast(effExpMinNs)

            // Only stay in HAL AE_MODE_ON if HAL is already actively using extended ISO above hwIsoMax
            // (where switching to AE_MODE_OFF would drop below the current preview brightness).
            if (!spotAeForFlash && !spotAeManualOverrideActive && rawDeltaEv > 0.25 && baseIso > hwIsoMax) {
                val perm = spotAePermanent
                cancelSpotAeConvergence()
                remeterAndLock(permanent = perm, triggerAf = false)
                return@post
            }

            val slowShutterFloorNs = if (stepEv > 0.0 && baseExpNs > 33_333_333L && baseExpNs <= effectiveMaxExp) {
                baseExpNs
            } else {
                0L
            }
            var (nextExp, nextIso, nextBoost) = solveSpotExposure(
                targetProd = targetProd,
                maxExpCapNs = 100_000_000L,
                minExpFloorNs = slowShutterFloorNs,
                snapAntibanding = true,
            )

            // Round 209: distinguish a true hardware bound from antibanding-snap quantization pinning
            // the command back to the previous step while significant exposure error still remains.
            val hwIsoMin = (isoRange?.lower ?: 50).coerceAtLeast(10)
            val atUpperBound = stepEv > 0.0 && nextExp >= effectiveMaxExp && nextIso >= hwIsoMax
            val atLowerBound = stepEv < 0.0 && nextExp <= effExpMinNs && nextIso <= hwIsoMin
            if (spotAeManualOverrideActive &&
                nextExp == spotAeCmdExpNs &&
                nextIso == spotAeCmdIso &&
                abs(rawDeltaEv) >= 0.20 &&
                !atUpperBound &&
                !atLowerBound
            ) {
                val unsnapped = solveSpotExposure(
                    targetProd = targetProd,
                    maxExpCapNs = 100_000_000L,
                    minExpFloorNs = slowShutterFloorNs,
                    snapAntibanding = false,
                )
                nextExp = unsnapped.first
                nextIso = unsnapped.second
                nextBoost = unsnapped.third
            }

            // If analog exposure (nextExp, nextIso) is already at the commanded value (including
            // at the manual hardware ceiling), lock cleanly instead of bouncing back to AE_MODE_ON.
            if (spotAeManualOverrideActive && nextExp == spotAeCmdExpNs && nextIso == spotAeCmdIso) {
                if (!isDragging && (atUpperBound || atLowerBound || abs(rawDeltaEv) < 0.20)) {
                    finishSpotAeConvergenceLocked(seq)
                }
                return@post
            }
            spotAeManualOverrideActive = true
            spotAeCmdExpNs = nextExp
            spotAeCmdIso = nextIso
            spotAeCmdBoost = nextBoost
            spotAeSteps += 1
            spotAeTagMatchedFrames = 0
            spotAeTagLastExpNs = 0L
            spotAeTagLastIso = 0
            spotAeExpectedTag = "spot_ae_${seq}_${spotAeSteps}"
            spotAeApplySubmittedMs = System.currentTimeMillis()
            spotAeWaitingApply = true
            updateRepeatingPreview(triggerAf = false)
        }
    }

    fun startFlashPrepare(
        afNx: Double?,
        afNy: Double?,
        aeNx: Double?,
        aeNy: Double?,
        triggerAf: Boolean = true,
        result: MethodChannel.Result? = null,
    ) {
        cameraHandler?.post {
            ensureAuxFlashDiscoveryAndCallbackLocked()
            val flashSrc = resolveFlashSource(activeChars, activeOpenCameraId, activeLensId, activeLensFacing)
            if (flashSrc == FlashSource.NONE || cameraDevice == null || captureSession == null) {
                resetFlashStateLocked(notify = true)
                activity.runOnUiThread { result?.success(false) }
                return@post
            }
            if (flashSrc == FlashSource.AUX_TORCH) {
                if (!setAuxTorchLocked(true)) {
                    resetFlashStateLocked(notify = true)
                    activity.runOnUiThread { result?.success(false) }
                    return@post
                }
            }
            cancelSplitAeRelock()
            clearLockedAeSnapshot()
            flashPrepAfStartRunnable?.let { cameraHandler?.removeCallbacks(it) }
            flashPrepAfStartRunnable = null
            flashPrepTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
            flashPrepTimeoutRunnable = null
            tapLockChangeStreak = 0
            val needAf = triggerAf && isAfSupported(activeChars)
            if (afNx != null && afNy != null) {
                afRegion = normalizedToSensorRect(afNx, afNy)
            } else if (needAf && afRegion == null) {
                // Ensure CONTROL_AF_REGIONS is explicitly populated for CONTROL_AF_MODE_AUTO on
                // Samsung/OEM HALs that otherwise skip or stall active single-shot AF without a region.
                afRegion = normalizedToSensorRect(0.5, 0.5)
            }
            if (aeNx != null && aeNy != null) {
                aeRegions = buildAeMeteringRegions(aeNx, aeNy)
                spotAeTargetX = aeNx.coerceIn(0.01, 0.99)
                spotAeTargetY = aeNy.coerceIn(0.01, 0.99)
                spotAeForFlash = true
                spotAeFlashPendingStart = true
            } else {
                spotAeForFlash = false
                spotAeFlashPendingStart = false
            }
            lockMode = AfAeLockMode.AUTO
            flashPrepState = FlashPrepState.PREPARING
            flashTorchActive = true
            flashCaptureActive = false
            flashPrepStartedMs = System.currentTimeMillis()
            flashPrepStableFrames = 0
            flashPrepPrevExpNs = 0L
            flashPrepPrevIso = 0
            flashPrepPrevNeutral = null
            flashPrepAwbStableFrames = 0
            flashPrepWaitAf = triggerAf
            flashPrepAfTriggered = false
            flashPrepAfTriggerMs = 0L
            flashPrepSawActiveScan = false
            flashPrepLitFrames = 0
            flashPrepAfRetries = 0
            notifyFlashState(FlashPrepState.PREPARING)

            if (needAf) {
                // Stage 1: Turn on torch in CONTROL_AF_MODE_AUTO and cancel any stale AF lock so
                // the scene is illuminated before triggering active single-shot AF (event-driven
                // after >=2 lit frames in previewCaptureCallback, with 400ms fallback below).
                updateRepeatingPreview(triggerAf = false, cancelAf = true)
                val afStart = Runnable {
                    if (flashPrepState == FlashPrepState.PREPARING && flashPrepWaitAf && !flashPrepAfTriggered) {
                        flashPrepAfTriggered = true
                        flashPrepAfTriggerMs = System.currentTimeMillis()
                        flashPrepSawActiveScan = false
                        updateRepeatingPreview(triggerAf = true)
                    }
                }
                flashPrepAfStartRunnable = afStart
                cameraHandler?.postDelayed(afStart, 400L)
            } else {
                // Split AE-only re-meter: keep existing locked focus untouched while torch illuminates.
                updateRepeatingPreview(triggerAf = false)
            }

            val timeout = Runnable {
                if (flashPrepState == FlashPrepState.PREPARING) {
                    completeFlashPrepareLocked(
                        lastAeExposureNs,
                        lastAeIso,
                        lastAePostRawBoost,
                        lastPreviewNeutral,
                        lastPreviewAwbGains,
                    )
                }
            }
            flashPrepTimeoutRunnable = timeout
            cameraHandler?.postDelayed(timeout, 3800L)
            activity.runOnUiThread { result?.success(true) }
        } ?: run {
            activity.runOnUiThread { result?.success(false) }
        }
    }

    fun cancelFlashMode() {
        cameraHandler?.post {
            cancelSplitAeRelock()
            clearLockedAeSnapshot()
            resetFlashStateLocked(notify = true)
            lockMode = AfAeLockMode.AUTO
            afRegion = null
            aeRegions = null
            lockedLumaGrid = null
            tapLockChangeStreak = 0
            updateRepeatingPreview(triggerAf = false, cancelAf = true)
        }
    }

    private fun unlockAfAeLocked() {
        cancelSplitAeRelock()
        clearLockedAeSnapshot()
        resetTapMotionUnlockState()
        lockMode = AfAeLockMode.AUTO
        afRegion = null
        aeRegions = null
        lockedLumaGrid = null
        tapLockChangeStreak = 0
        priorityAeSpotActive = false
        priorityAePermanentConverging = false
        priorityAeContinuousDrag = false
        priorityAePermanentSteps = 0
        priorityAePermanentStartMs = 0L
        priorityAeHoldUntilMs = 0L
        priorityAeLastStepMs = 0L
        updateRepeatingPreview(triggerAf = false)
    }

    fun unlockAfAe() {
        cameraHandler?.post {
            unlockAfAeLocked()
        }
    }

    private fun sampleGlobalLinYAndClip(image: Image): Pair<Double, Double> {
        val w = image.width
        val h = image.height
        if (w <= 0 || h <= 0) return Pair(lastPreviewAvgLinY, 0.0)
        val yPlane = image.planes[0]
        val yBuf = yPlane.buffer
        val yRowStride = yPlane.rowStride
        val yPixelStride = yPlane.pixelStride
        val yLimit = yBuf.limit()
        val tmLin = lastPreviewTonemapLinLut
        val useTm = tmLin != null && tmLin.size == 256
        val cols = 32
        val rows = 24
        var sumY = 0.0
        var clipped = 0
        var count = 0
        for (ry in 0 until rows) {
            val py = ((ry + 0.5) * h / rows).toInt().coerceIn(0, h - 1)
            val rowBase = py * yRowStride
            for (rx in 0 until cols) {
                val px = ((rx + 0.5) * w / cols).toInt().coerceIn(0, w - 1)
                val idx = rowBase + px * yPixelStride
                if (idx < 0 || idx >= yLimit) continue
                val yU8 = yBuf.get(idx).toInt() and 0xFF
                val linY = if (useTm) tmLin!![yU8] else fallbackInvIspLinLut[yU8]
                sumY += linY
                if (linY >= 0.95) clipped += 1
                count += 1
            }
        }
        if (count <= 0) return Pair(lastPreviewAvgLinY, 0.0)
        return Pair((sumY / count.toDouble()).coerceIn(0.002, 0.99), clipped.toDouble() / count.toDouble())
    }

    private fun stepPriorityAeFromImage(image: Image) {
        val mShutter = manualShutterNs
        val mIso = manualIso
        if (mShutter == null && mIso == null) return
        if (subPreviewDisabledByFallback) return
        if (capturingNow.get() || hdrBurstWaiting.get() || flashCaptureActive || flashPrepState != FlashPrepState.OFF) return
        val isPermanentLock = (lockMode == AfAeLockMode.PERMANENT)
        if (isPermanentLock && !priorityAePermanentConverging) return
        if (priorityAeWaitingApply) return

        val seq = priorityAeSeq
        val imgTs = image.timestamp
        val confirmedTs = priorityAeConfirmedTs
        if (confirmedTs != 0L && imgTs != 0L && imgTs < confirmedTs) return

        val now = System.currentTimeMillis()
        if (isPermanentLock && priorityAePermanentConverging) {
            if (priorityAeContinuousDrag) {
                if (priorityAePermanentStartMs > 0L && (now - priorityAePermanentStartMs) >= 2500L) {
                    priorityAePermanentConverging = false
                    priorityAeContinuousDrag = false
                    return
                }
            } else {
                if (priorityAePermanentSteps >= 10 ||
                    (priorityAePermanentStartMs > 0L && (now - priorityAePermanentStartMs) >= 2400L)
                ) {
                    priorityAePermanentConverging = false
                    return
                }
            }
        }
        val minIntervalMs = if (isPermanentLock && priorityAePermanentConverging) {
            max(120L, (priorityAeCmdExpNs / 1_000_000L) * 4L / 3L)
        } else {
            max(180L, (priorityAeCmdExpNs / 1_000_000L) * 3L / 2L)
        }
        if (now - priorityAeLastStepMs < minIntervalMs) return

        val (measuredLinY, clippedFrac) = if (priorityAeSpotActive) {
            Pair(sampleSpotLinY(image, priorityAeSpotX, priorityAeSpotY), 0.0)
        } else {
            sampleGlobalLinYAndClip(image)
        }

        val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
        val baseNeutral = priorityAeNeutralBaseLinY.takeIf { it > 0.005 } ?: 0.18
        val targetLinY = (baseNeutral * 2.0.pow(evSteps.toDouble() * evStep)).coerceIn(0.015, 0.65)

        // Mode M: both shutter & ISO locked -> compute live meter deviation only, never adjust exposure
        if (mShutter != null && mShutter > 0L && mIso != null && mIso > 0) {
            val deltaEv = if (measuredLinY >= 0.95) {
                3.0
            } else if (measuredLinY <= 0.004) {
                -3.0
            } else {
                ln(measuredLinY / targetLinY) / ln(2.0)
            }
            priorityAeMeterDeltaEv = deltaEv.coerceIn(-4.0, 4.0)
            priorityAeMeterStatus = when {
                deltaEv > 0.4 -> "over_clamped"
                deltaEv < -0.4 -> "under_clamped"
                else -> "ok"
            }
            priorityAeLastStepMs = now
            return
        }

        // Hold window guard after direction reversal (anti-hunting)
        if (now < priorityAeHoldUntilMs) {
            val relDiff = abs(measuredLinY - priorityAeHoldRefY) / max(priorityAeHoldRefY, 0.005)
            if (relDiff <= 0.25 && clippedFrac <= 0.12) return
        }

        val errEv = when {
            measuredLinY >= 0.90 || clippedFrac > 0.10 -> if (clippedFrac > 0.18) -1.5 else -1.0
            measuredLinY <= 0.005 -> 1.2
            else -> ln(targetLinY / measuredLinY) / ln(2.0)
        }
        if (!priorityAeSpotActive && errEv > 0.0 && clippedFrac > 0.06) {
            return
        }
        val absErr = abs(errEv)
        if (absErr <= 0.12) {
            priorityAeMeterStatus = "ok"
            priorityAeMeterDeltaEv = 0.0
            if (isPermanentLock && priorityAePermanentConverging && !priorityAeContinuousDrag) {
                priorityAePermanentConverging = false
            }
            return
        }
        var stepEv = when {
            absErr > 1.2 -> (errEv * 0.80).coerceIn(-2.0, 2.0)
            absErr > 0.5 -> (errEv * 0.68).coerceIn(-1.2, 1.2)
            else -> (errEv * 0.52).coerceIn(-0.45, 0.45)
        }
        val dir = if (stepEv > 0.0) 1 else -1
        val reversed = priorityAeLastDir != 0 && dir != priorityAeLastDir && (now - priorityAeLastDirMs) < 2000L
        if (reversed) {
            stepEv *= 0.5
            priorityAeHoldUntilMs = now + 700L
            priorityAeHoldRefY = measuredLinY
        }
        priorityAeLastDir = dir
        priorityAeLastDirMs = now
        priorityAeLastStepMs = now

        val matchedRec = lookupPreviewExposureRecordLocked(imgTs)
        val frameExpNs = matchedRec?.expNs?.takeIf { it > 0L }
            ?: priorityAeCmdExpNs.takeIf { it > 0L }
            ?: lastAeExposureNs.coerceAtLeast(1_000_000L)
        val frameHwIso = matchedRec?.iso?.takeIf { it > 0 }
            ?: priorityAeCmdIso.takeIf { it > 0 }
            ?: lastAeIso.coerceAtLeast(50)
        val analogFrameProd = (frameExpNs.toDouble() * frameHwIso.toDouble()).coerceAtLeast(1.0)
        val desiredAnalogProd = (analogFrameProd * 2.0.pow(stepEv)).coerceAtLeast(1.0)

        val (effExpMinNs, effExpMaxNs) = resolveEffectiveExposureRange()
        val (effIsoMin, effIsoMaxTotal) = resolveEffectiveIsoRange()
        val sensorChars = activeStillChars ?: activeChars
        val isoRange = sensorChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            ?: activeChars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val hwIsoMin = (isoRange?.lower ?: effIsoMin).coerceAtLeast(10)
        val hwIsoMax = (isoRange?.upper ?: effIsoMaxTotal).coerceAtLeast(hwIsoMin)
        val previewMaxCap = resolvePriorityPreviewMaxExpNs(effExpMinNs, effExpMaxNs)

        if (mShutter != null && mShutter > 0L && mIso == null) {
            // Tv (Shutter-Priority): keep shutter fixed, solve ISO
            val clampedManualExp = mShutter.coerceIn(effExpMinNs, effExpMaxNs)
            val neededTotalIso = desiredAnalogProd / clampedManualExp.toDouble()
            val clampedTotalIso = neededTotalIso.roundToInt().coerceIn(effIsoMin, effIsoMaxTotal)
            if (neededTotalIso > effIsoMaxTotal.toDouble() * 1.05) {
                priorityAeMeterStatus = "under_clamped"
                priorityAeMeterDeltaEv = -(ln(neededTotalIso / effIsoMaxTotal.toDouble()) / ln(2.0)).coerceIn(0.0, 4.0)
            } else if (neededTotalIso < effIsoMin.toDouble() * 0.95) {
                priorityAeMeterStatus = "over_clamped"
                priorityAeMeterDeltaEv = (ln(effIsoMin.toDouble() / neededTotalIso) / ln(2.0)).coerceIn(0.0, 4.0)
            } else {
                priorityAeMeterStatus = "ok"
                priorityAeMeterDeltaEv = 0.0
            }
            val nextProd = (clampedManualExp.toDouble() * clampedTotalIso.toDouble()).coerceAtLeast(1.0)
            val prevSolved = priorityAeSolvedTotalIso
            autoCompensatedTotalIso = clampedTotalIso.toDouble()
            priorityAeSolvedCaptureExpNs = clampedManualExp
            priorityAeSolvedTotalIso = clampedTotalIso
            if (prevSolved > 0 && abs(clampedTotalIso - prevSolved).toDouble() / prevSolved.toDouble() < 0.025) {
                if (isPermanentLock && priorityAePermanentConverging && !priorityAeContinuousDrag &&
                    (priorityAeMeterStatus != "ok" || absErr <= 0.12)
                ) {
                    priorityAePermanentConverging = false
                }
                return
            }
            if (isPermanentLock && priorityAePermanentConverging && !priorityAeContinuousDrag) {
                priorityAePermanentSteps += 1
            }
            // Round 209: arm waiting flag synchronously before posting so subPreview cannot re-enter.
            priorityAeWaitingApply = true
            priorityAeApplySubmittedMs = now
            cameraHandler?.post {
                if (priorityAeSeq != seq || manualShutterNs == null || manualIso != null) {
                    priorityAeWaitingApply = false
                    return@post
                }
                manualAnchorProduct = nextProd
                manualAnchorEvSteps = evSteps
                priorityAeExpectedTag = "prio_ae_${seq}_${System.currentTimeMillis()}"
                priorityAeApplySubmittedMs = System.currentTimeMillis()
                priorityAeTagMatchedFrames = 0
                priorityAeTagLastExpNs = 0L
                priorityAeTagLastIso = 0
                updateRepeatingPreview(triggerAf = false)
            }
        } else if (mShutter == null && mIso != null && mIso > 0) {
            // Av (ISO-Priority): keep ISO fixed, solve Shutter
            val clampedTotalIso = mIso.coerceIn(effIsoMin, effIsoMaxTotal)
            val lockedHwIso = clampedTotalIso.coerceIn(hwIsoMin, hwIsoMax)
            val rawExpNs = (desiredAnalogProd / lockedHwIso.toDouble()).roundToLong()
            var solvedExpNs = rawExpNs.coerceIn(effExpMinNs, effExpMaxNs)
            // Optional antibanding snap for flicker-prone shutter speeds when quantization error < 0.25 EV
            val halfCycleNs = when (antibandingMode) {
                "50hz" -> 10_000_000L
                "60hz" -> 8_333_333L
                else -> 0L
            }
            val prevSolved = priorityAeSolvedCaptureExpNs
            if (halfCycleNs > 0L && solvedExpNs >= halfCycleNs && solvedExpNs <= previewMaxCap) {
                val snapped = snapShutterForAntibanding(solvedExpNs, effExpMinNs, previewMaxCap)
                val pinnedBySnap = prevSolved > 0L && snapped == prevSolved && absErr >= 0.20 && rawExpNs in effExpMinNs..effExpMaxNs
                if (!pinnedBySnap && snapped > 0L && abs(ln(snapped.toDouble() / solvedExpNs.toDouble()) / ln(2.0)) < 0.25) {
                    solvedExpNs = snapped
                }
            }
            if (rawExpNs > (effExpMaxNs * 1.05).roundToLong()) {
                priorityAeMeterStatus = "under_clamped"
                priorityAeMeterDeltaEv = -(ln(rawExpNs.toDouble() / effExpMaxNs.toDouble()) / ln(2.0)).coerceIn(0.0, 4.0)
            } else if (rawExpNs < (effExpMinNs * 0.95).roundToLong()) {
                priorityAeMeterStatus = "over_clamped"
                priorityAeMeterDeltaEv = (ln(effExpMinNs.toDouble() / max(rawExpNs, 1L).toDouble()) / ln(2.0)).coerceIn(0.0, 4.0)
            } else {
                priorityAeMeterStatus = "ok"
                priorityAeMeterDeltaEv = 0.0
            }
            val nextProd = (solvedExpNs.toDouble() * clampedTotalIso.toDouble()).coerceAtLeast(1.0)
            autoCompensatedShutterNs = solvedExpNs.toDouble()
            priorityAeSolvedCaptureExpNs = solvedExpNs
            priorityAeSolvedTotalIso = clampedTotalIso
            if (prevSolved > 0L && abs(solvedExpNs - prevSolved).toDouble() / prevSolved.toDouble() < 0.025) {
                if (isPermanentLock && priorityAePermanentConverging && !priorityAeContinuousDrag &&
                    (priorityAeMeterStatus != "ok" || absErr <= 0.12)
                ) {
                    priorityAePermanentConverging = false
                }
                return
            }
            if (isPermanentLock && priorityAePermanentConverging && !priorityAeContinuousDrag) {
                priorityAePermanentSteps += 1
            }
            // Round 209: arm waiting flag synchronously before posting so subPreview cannot re-enter.
            priorityAeWaitingApply = true
            priorityAeApplySubmittedMs = now
            cameraHandler?.post {
                if (priorityAeSeq != seq || manualShutterNs != null || manualIso == null) {
                    priorityAeWaitingApply = false
                    return@post
                }
                manualAnchorProduct = nextProd
                manualAnchorEvSteps = evSteps
                priorityAeExpectedTag = "prio_ae_${seq}_${System.currentTimeMillis()}"
                priorityAeApplySubmittedMs = System.currentTimeMillis()
                priorityAeTagMatchedFrames = 0
                priorityAeTagLastExpNs = 0L
                priorityAeTagLastIso = 0
                updateRepeatingPreview(triggerAf = false)
            }
        }
    }

    private fun handleSubPreviewImage(image: Image) {
        if (capturingNow.get()) {
            // Safety guard: never let a stalled capture permanently freeze sub-preview
            if (System.currentTimeMillis() - captureStartedMs < 8000L) return
            capturingNow.set(false)
        }
        // High-frequency Spot-AE closed-loop sampling runs BEFORE the sub-preview FPS throttle
        // so tap-to-meter converges quickly regardless of sub-preview framerate.
        if (spotAeConverging && !spotAeWaitingApply && !capturingNow.get()) {
            val seq = spotAeSessionSeq
            val imgTs = image.timestamp
            val confirmedTs = spotAeConfirmedTs
            if (confirmedTs == 0L || imgTs == 0L || imgTs >= confirmedTs) {
                val spotY = sampleSpotLinY(image, spotAeTargetX, spotAeTargetY)
                stepSpotAeFromSample(seq, imgTs, spotY)
            }
        }
        // Round 207: Continuous Tv/Av closed-loop YUV metering also runs BEFORE the sub-preview FPS throttle.
        if (manualShutterNs != null || manualIso != null) {
            stepPriorityAeFromImage(image)
        }
        val now = System.currentTimeMillis()
        if (now - lastSubFrameMs < subPreviewIntervalMs) return
        lastSubFrameMs = now

        val w = image.width
        val h = image.height
        val yPlane = image.planes[0]
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]
        val yBuf = yPlane.buffer
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer
        val yRowStride = yPlane.rowStride
        val yPixelStride = yPlane.pixelStride
        val uRowStride = uPlane.rowStride
        val uPixelStride = uPlane.pixelStride
        val vRowStride = vPlane.rowStride
        val vPixelStride = vPlane.pixelStride
        val yLimit = yBuf.limit()
        val uLimit = uBuf.limit()
        val vLimit = vBuf.limit()
        val yuvLayoutInfo = "${w}x${h} Y(rs=$yRowStride,ps=$yPixelStride,lim=$yLimit) U(rs=$uRowStride,ps=$uPixelStride,lim=$uLimit) V(rs=$vRowStride,ps=$vPixelStride,lim=$vLimit)"

        // 1. Single-tap temporary AF/AE lock clears strictly via IMU turn/shake detection
        // (startTapMotionListenerOnUi), keeping stationary scenes locked regardless of brightness.

        // 2. Exact fixed-point downscale + rotate to upright portrait RGBA8 (180px normal / 240px swapped)
        val targetShort = subPreviewTargetShortSide.coerceIn(120, 320)
        val minDim = min(w, h).coerceAtLeast(1)
        val sw: Int
        val sh: Int
        if (minDim > targetShort) {
            if (w <= h) {
                sw = targetShort
                sh = max(1, ((h.toLong() * targetShort) / w).toInt())
            } else {
                sh = targetShort
                sw = max(1, ((w.toLong() * targetShort) / h).toInt())
            }
        } else {
            sw = w
            sh = h
        }
        val stepXFp = ((w.toLong() shl 16) / sw.toLong()).toInt()
        val stepYFp = ((h.toLong() shl 16) / sh.toLong()).toInt()
        val rotate90 = (sensorOrientation == 90)
        val rotate270 = (sensorOrientation == 270)
        val outW = if (rotate90 || rotate270) sh else sw
        val outH = if (rotate90 || rotate270) sw else sh
        val rgba = ByteArray(outW * outH * 4)
        val tmRemap = lastPreviewTonemapRemapU8
        val tmLin = lastPreviewTonemapLinLut
        val usedTmInv = tmRemap != null && tmLin != null
        var sumLinY = 0.0
        var clippedPx = 0
        val totalPx = max(1, sw * sh)

        for (sy in 0 until sh) {
            val iy = ((sy * stepYFp) ushr 16).coerceAtMost(h - 1)
            val uvY = iy shr 1
            for (sx in 0 until sw) {
                val ix = ((sx * stepXFp) ushr 16).coerceAtMost(w - 1)
                val yIdx = iy * yRowStride + ix * yPixelStride
                val uIdx = uvY * uRowStride + (ix shr 1) * uPixelStride
                val vIdx = uvY * vRowStride + (ix shr 1) * vPixelStride
                val yVal = if (yIdx in 0 until yLimit) (yBuf.get(yIdx).toInt() and 0xFF) else 0
                val uVal = if (uIdx in 0 until uLimit) (uBuf.get(uIdx).toInt() and 0xFF) - 128 else 0
                val vVal = if (vIdx in 0 until vLimit) (vBuf.get(vIdx).toInt() and 0xFF) - 128 else 0

                // Exact Android JFIF Full-Range BT.601 YUV -> sRGB conversion
                var r = (yVal + 1.402f * vVal).roundToInt()
                var g = (yVal - 0.344136f * uVal - 0.714136f * vVal).roundToInt()
                var b = (yVal + 1.772f * uVal).roundToInt()
                if (r < 0) r = 0 else if (r > 255) r = 255
                if (g < 0) g = 0 else if (g > 255) g = 255
                if (b < 0) b = 0 else if (b > 255) b = 255

                val linR = if (usedTmInv) tmLin!![r] else fallbackInvIspLinLut[r]
                val linG = if (usedTmInv) tmLin!![g] else fallbackInvIspLinLut[g]
                val linB = if (usedTmInv) tmLin!![b] else fallbackInvIspLinLut[b]
                val linY = 0.2126 * linR + 0.7152 * linG + 0.0722 * linB
                sumLinY += linY
                if (max(linR, max(linG, linB)) >= 0.96) {
                    clippedPx += 1
                }

                val outR = if (usedTmInv) tmRemap!![r] else fallbackInvIspRemapU8[r]
                val outG = if (usedTmInv) tmRemap!![g] else fallbackInvIspRemapU8[g]
                val outB = if (usedTmInv) tmRemap!![b] else fallbackInvIspRemapU8[b]

                val (baseDx, baseDy) = when {
                    rotate90 -> Pair(sh - 1 - sy, sx)
                    rotate270 -> Pair(sy, sw - 1 - sx)
                    sensorOrientation == 180 -> Pair(sw - 1 - sx, sh - 1 - sy)
                    else -> Pair(sx, sy)
                }
                val (dx, dy) = when (activeOrientationFix) {
                    "flipV" -> Pair(baseDx, outH - 1 - baseDy)
                    "flipH" -> Pair(outW - 1 - baseDx, baseDy)
                    "rotate180" -> Pair(outW - 1 - baseDx, outH - 1 - baseDy)
                    else -> Pair(baseDx, baseDy)
                }
                val outIdx = (dy * outW + dx) * 4
                rgba[outIdx] = outR
                rgba[outIdx + 1] = outG
                rgba[outIdx + 2] = outB
                rgba[outIdx + 3] = 255.toByte()
            }
        }
        val avgLinY = (sumLinY / totalPx.toDouble()).coerceIn(0.005, 0.95)
        lastPreviewAvgLinY = avgLinY

        // Closed-loop Auto-AE zero-point calibration (when HAL AE is driving exposure)
        // and aggressive dark slow-shutter assist (ISO > 400 -> trade ISO for 1/10s shutter).
        val autoModeFree = manualShutterNs == null &&
            manualIso == null &&
            lockMode == AfAeLockMode.AUTO &&
            !capturingNow.get()
        if (autoModeFree &&
            !autoDarkSlowShutterActive &&
            evSteps == 0 &&
            (now - lastAutoMeterAdjustMs >= 650L)
        ) {
            val chars = activeChars
            val evRange = chars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
            val evStep = chars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
            if (evRange != null && evStep > 1e-4 && evRange.upper > 0) {
                val maxBiasSteps = (1.5 / evStep).roundToInt().coerceIn(0, evRange.upper)
                val clippedFrac = clippedPx.toDouble() / totalPx.toDouble()
                val curBias = autoMeterBiasSteps
                val nextBias = when {
                    clippedFrac < 0.025 && avgLinY < 0.135 && curBias < maxBiasSteps -> curBias + 1
                    (clippedFrac > 0.08 || avgLinY > 0.265) && curBias > 0 -> curBias - 1
                    else -> curBias
                }
                if (nextBias != curBias) {
                    autoMeterBiasSteps = nextBias
                    lastAutoMeterAdjustMs = now
                    cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                }
            }
        }

        if (autoModeFree && (now - lastAutoDarkAdjustMs >= 200L)) {
            val charsDark = activeStillChars ?: activeChars
            val clippedFracDark = clippedPx.toDouble() / totalPx.toDouble()
            val (effMinNs, effMaxNs) = resolveEffectiveExposureRange()
            val isoRangeDark = charsDark?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            val hwMinIsoDark = (isoRangeDark?.lower ?: 50).coerceAtLeast(10)
            val hwMaxIsoDark = (isoRangeDark?.upper ?: 3200).coerceAtLeast(hwMinIsoDark)
            val boostRangeDark = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                charsDark?.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
            } else null
            val minBoostDark = (boostRangeDark?.lower ?: 100).coerceAtLeast(100)
            val maxBoostDark = (boostRangeDark?.upper ?: 100).coerceAtLeast(minBoostDark)

            // Shutter-first solver targeting ISO <= 800: opens shutter cap to 1/10s (100ms)
            // whenever 60ms would require ISO > 750, dropping back to 60ms only below ISO 480
            // (hysteresis prevents 60ms <-> 100ms cap oscillation).
            fun solveDarkSlowSpec(targetProd: Double): Triple<Long, Int, Int> {
                if (targetProd > 60_000_000.0 * 750.0) {
                    autoDarkUse100msCap = true
                } else if (targetProd <= 60_000_000.0 * 480.0) {
                    autoDarkUse100msCap = false
                }
                val capNs = if (autoDarkUse100msCap) 100_000_000L else 60_000_000L
                val darkMaxNs = min(effMaxNs, capNs).coerceAtLeast(effMinNs)
                val maxExpForMinIso = (targetProd / hwMinIsoDark.toDouble())
                    .roundToLong()
                    .coerceIn(effMinNs, darkMaxNs)
                val snappedExp = snapShutterForAntibanding(maxExpForMinIso, effMinNs, darkMaxNs)
                    .coerceIn(effMinNs, darkMaxNs)
                val neededTotalIso = (targetProd / snappedExp.toDouble()).coerceAtLeast(hwMinIsoDark.toDouble())
                val nextIso = neededTotalIso.roundToInt().coerceIn(hwMinIsoDark, hwMaxIsoDark)
                val nextBoost = if (nextIso > 0 && neededTotalIso > nextIso.toDouble() * 1.02) {
                    ((neededTotalIso / nextIso.toDouble()) * 100.0).roundToInt().coerceIn(minBoostDark, maxBoostDark)
                } else {
                    minBoostDark
                }
                return Triple(snappedExp, nextIso, nextBoost)
            }

            if (!autoDarkSlowShutterActive) {
                val effTotalIso = lastAeIso.toDouble() * (lastAePostRawBoost.coerceIn(100, 1600) / 100.0)
                val aeStateNow = lastPreviewCaptureResult?.get(CaptureResult.CONTROL_AE_STATE)
                val aeSettledForDark = aeStateNow == CameraMetadata.CONTROL_AE_STATE_CONVERGED ||
                    aeStateNow == CameraMetadata.CONTROL_AE_STATE_LOCKED
                val exitCooldownPassed = (now - autoDarkExitMs) >= 2500L || avgLinY < 0.04 || effTotalIso > 900.0
                val maxCapAvailNs = min(effMaxNs, 100_000_000L).coerceAtLeast(effMinNs)
                val canExtendShutter = maxCapAvailNs >= 50_000_000L &&
                    lastAeExposureNs >= 20_000_000L &&
                    lastAeExposureNs < maxCapAvailNs - 5_000_000L
                val needsSlowShutter = (effTotalIso > 480.0 && lastAeExposureNs >= 25_000_000L) ||
                    (effTotalIso > 600.0 && lastAeExposureNs >= 20_000_000L)
                if (lastAeHasTelemetry &&
                    exitCooldownPassed &&
                    aeSettledForDark &&
                    canExtendShutter &&
                    needsSlowShutter &&
                    avgLinY < 0.22 &&
                    clippedFracDark < 0.04
                ) {
                    autoDarkLowCount += 1
                    if (autoDarkLowCount >= 2) {
                        val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
                        val targetY = (0.165 * 2.0.pow(evSteps.toDouble() * evStep)).coerceIn(0.035, 0.42)
                        var targetProd = (lastAeExposureNs.toDouble() * effTotalIso).coerceAtLeast(1.0)
                        // If HAL AE was underexposed despite high ISO, jump closer to targetY on entry
                        if (avgLinY < targetY * 0.65 && clippedFracDark < 0.02) {
                            val lift = (targetY / avgLinY.coerceAtLeast(0.012)).pow(0.75).coerceIn(1.15, 2.8)
                            targetProd *= lift
                        }
                        autoDarkUse100msCap = targetProd > 60_000_000.0 * 750.0
                        val (snappedExp, nextIso, nextBoost) = solveDarkSlowSpec(targetProd)
                        if (snappedExp > lastAeExposureNs + 5_000_000L) {
                            autoDarkShutterNs = snappedExp
                            autoDarkIso = nextIso
                            autoDarkBoost = nextBoost
                            autoDarkSlowShutterActive = true
                            autoDarkOverbrightCount = 0
                            autoMeterBiasSteps = 0
                            lastAutoDarkAdjustMs = now
                            autoDarkLastDir = 0
                            autoDarkLastDirMs = 0L
                            autoDarkHoldUntilMs = 0L
                            autoDarkHoldRefY = 0.0
                            cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                        }
                    }
                } else {
                    autoDarkLowCount = 0
                }
            } else {
                // Fast log-domain closed-loop tracking while holding slow shutter (up to 1/10s):
                // 1) Fast settling (>=220ms once telemetry matches, 650ms fallback) so exposure
                //    converges in 1-2 steps instead of stepping slowly over several seconds.
                // 2) Proportional EV step: large errors (>1.2 EV) jump up to +/-2.0 EV in one step;
                //    medium errors use 0.72x; fine errors use 0.55x with +/-0.25 EV deadband.
                // 3) Wide ~1.0 EV exit hysteresis + 2-frame overbright debounce + 2.5s re-entry
                //    cooldown to eliminate Auto <-> slow-shutter hunting.
                val elapsedSinceAdjust = now - lastAutoDarkAdjustMs
                val curTotalIso = autoDarkIso.toDouble() * (autoDarkBoost.coerceIn(100, 1600) / 100.0)
                val actualTotalIso = lastAeIso.toDouble() * (lastAePostRawBoost.coerceIn(100, 1600) / 100.0)
                val expSettled = autoDarkShutterNs <= 0L ||
                    abs(lastAeExposureNs - autoDarkShutterNs).toDouble() / autoDarkShutterNs.toDouble() <= 0.15
                val isoSettled = curTotalIso <= 0.0 ||
                    abs(actualTotalIso - curTotalIso) / curTotalIso <= 0.15
                val settled = (lastAeHasTelemetry && expSettled && isoSettled) || elapsedSinceAdjust >= 650L

                val holdActive = if (now < autoDarkHoldUntilMs) {
                    val holdRef = autoDarkHoldRefY.coerceAtLeast(1e-4)
                    val relChange = abs(avgLinY - holdRef) / holdRef
                    if (relChange > 0.25 || clippedFracDark > 0.12) {
                        autoDarkHoldUntilMs = 0L
                        false
                    } else {
                        true
                    }
                } else {
                    false
                }

                if (clippedFracDark > 0.14 || avgLinY > 0.38) {
                    autoDarkOverbrightCount += 1
                    if (autoDarkOverbrightCount >= 2) {
                        clearAutoDarkSlowShutter(recordExitCooldown = true)
                        lastAutoDarkAdjustMs = now
                        cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                    }
                } else {
                    autoDarkOverbrightCount = 0
                    if (elapsedSinceAdjust >= 220L && settled && !holdActive) {
                        val evStep = activeChars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
                        val targetY = (0.165 * 2.0.pow(evSteps.toDouble() * evStep)).coerceIn(0.035, 0.42)
                        val curProd = (autoDarkShutterNs.toDouble() * curTotalIso).coerceAtLeast(1.0)
                        // ~1.0 EV below entry threshold to eliminate Auto <-> slow-shutter hunting
                        val exitProdThreshold = 33_333_333.0 * 240.0

                        val rawRatio = (targetY / avgLinY.coerceAtLeast(0.004)).coerceIn(0.125, 8.0)
                        val errEv = kotlin.math.ln(rawRatio) / kotlin.math.ln(2.0)
                        var stepEv = when {
                            clippedFracDark > 0.08 -> -0.45
                            errEv > 0.25 && clippedFracDark > 0.025 -> 0.0
                            abs(errEv) <= 0.25 -> 0.0
                            abs(errEv) > 1.2 -> (errEv * 0.85).coerceIn(-2.0, 2.0)
                            abs(errEv) > 0.5 -> (errEv * 0.72).coerceIn(-1.2, 1.2)
                            else -> (errEv * 0.55).coerceIn(-0.45, 0.45)
                        }
                        if (abs(stepEv) > 0.04) {
                            val dir = if (stepEv > 0.0) 1 else -1
                            val isReversal = autoDarkLastDir != 0 && dir != autoDarkLastDir && (now - autoDarkLastDirMs) <= 2500L
                            if (isReversal) {
                                stepEv *= 0.5
                                autoDarkHoldUntilMs = now + 900L
                                autoDarkHoldRefY = avgLinY
                            }
                            val newProd = (curProd * 2.0.pow(stepEv)).coerceAtLeast(1.0)
                            if (newProd <= exitProdThreshold) {
                                clearAutoDarkSlowShutter(recordExitCooldown = true)
                                lastAutoDarkAdjustMs = now
                                cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                            } else {
                                val (snappedExp, nextIso, nextBoost) = solveDarkSlowSpec(newProd)
                                if (snappedExp != autoDarkShutterNs || nextIso != autoDarkIso || nextBoost != autoDarkBoost) {
                                    autoDarkShutterNs = snappedExp
                                    autoDarkIso = nextIso
                                    autoDarkBoost = nextBoost
                                    lastAutoDarkAdjustMs = now
                                    autoDarkLastDir = dir
                                    autoDarkLastDirMs = now
                                    cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                                }
                            }
                        }
                    }
                }
            }
        } else if (autoDarkSlowShutterActive && (manualShutterNs != null || manualIso != null || lockMode != AfAeLockMode.AUTO)) {
            clearAutoDarkSlowShutter()
        }
        val effectiveSubExpNs = when {
            manualShutterNs != null && manualShutterNs!! > 0L -> manualShutterNs!!
            manualIso != null && manualIso!! > 0 -> priorityAeSolvedCaptureExpNs.takeIf { it > 0L }
                ?: autoCompensatedShutterNs.roundToLong().coerceAtLeast(1_000L)
            else -> lastAeExposureNs
        }
        val frame = SubPreviewFrame(
            width = outW,
            height = outH,
            rgba = rgba,
            previewAvgLinY = avgLinY,
            exposureNs = effectiveSubExpNs,
            capturedMs = now,
            usedTonemapInverse = usedTmInv,
            yuvLayoutInfo = yuvLayoutInfo,
        )
        latestSubFrame.set(frame)
        lastPreviewSnapshot.set(frame)
    }

    fun grabSubpreviewFrame(): Map<String, Any>? {
        val frame = latestSubFrame.getAndSet(null) ?: return null
        return mapOf(
            "width" to frame.width,
            "height" to frame.height,
            "rgba" to frame.rgba,
            "previewAvgLinY" to frame.previewAvgLinY,
            "exposureNs" to frame.exposureNs,
        )
    }

    private fun computeBracketExposureSpec(
        baseExpNs: Long,
        baseIso: Int,
        deltaStops: Int,
        chars: CameraCharacteristics,
        basePostRawBoost: Int = 100,
        manualSlowShutterNs: Long? = null,
    ): Triple<Long, Int, Int> {
        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val boostRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            chars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
        } else null
        val minExp = (expRange?.lower ?: 100_000L).coerceAtLeast(10_000L)
        val maxExp = (expRange?.upper ?: 1_000_000_000L).coerceAtLeast(minExp)
        val minIso = (isoRange?.lower ?: 50).coerceAtLeast(10)
        val maxIso = (isoRange?.upper ?: 6400).coerceAtLeast(minIso)
        val minBoost = (boostRange?.lower ?: 100).coerceAtLeast(100)
        val maxBoost = (boostRange?.upper ?: 100).coerceAtLeast(minBoost)

        val boostScale = basePostRawBoost.coerceIn(100, 1600).toDouble() / 100.0
        val effBaseIso = baseIso.toDouble() * boostScale
        val factor = 2.0.pow(deltaStops.toDouble())
        val targetProd = (baseExpNs.toDouble() * effBaseIso * factor).coerceAtLeast(1.0)
        return if (deltaStops < 0) {
            // Round 115: Underexposure (-EV) strategy:
            // - Slow/dark shutter (> 1/60s): shorten shutter FIRST down to 1/100s (10ms, antibanding-safe
            //   & blur-free), then lower ISO toward minIso, and shorten shutter further only if ISO hits minIso.
            //   Prevents -3/-6 EV frames from staying at 500ms (+1.0s wasted exposure + highlight motion blur).
            // - Fast daytime shutter (<= 1/60s): lower ISO first (boost=100) for cleaner highlights, then shorten shutter.
            if (baseExpNs > 16_666_667L) {
                val fastFloorNs = 10_000_000L.coerceIn(minExp, maxExp)
                val expCapNs = min(maxExp, baseExpNs).coerceAtLeast(fastFloorNs)
                val rawFastExp = (targetProd / baseIso.toDouble().coerceAtLeast(1.0))
                    .roundToLong()
                    .coerceIn(fastFloorNs, expCapNs)
                val snappedFastExp = snapShutterForAntibanding(rawFastExp, fastFloorNs, expCapNs)
                val neededIso = (targetProd / snappedFastExp.toDouble()).roundToInt()
                if (neededIso >= minIso) {
                    Triple(snappedFastExp, neededIso.coerceIn(minIso, maxIso), minBoost)
                } else {
                    val deeperExp = (targetProd / minIso.toDouble()).roundToLong().coerceIn(minExp, maxExp)
                    val snappedDeepExp = snapShutterForAntibanding(deeperExp, minExp, maxExp)
                    val finalIso = (targetProd / snappedDeepExp.toDouble()).roundToInt().coerceIn(minIso, maxIso)
                    Triple(snappedDeepExp, finalIso, minBoost)
                }
            } else {
                val rawIso = (effBaseIso * factor).roundToInt().coerceIn(minIso, maxIso)
                val rawExp = (targetProd / rawIso.toDouble()).roundToLong().coerceIn(minExp, maxExp)
                val snappedExp = snapShutterForAntibanding(rawExp, minExp, maxExp)
                val finalIso = (targetProd / snappedExp.toDouble()).roundToInt().coerceIn(minIso, maxIso)
                Triple(snappedExp, finalIso, minBoost)
            }
        } else {
            // Round 100 Overexposure (+EV, priority up to +4 EV):
            // - Prioritize lengthening shutter up to handheld limit 1/10s (100ms) first for true photon SNR.
            // - Cap pure analog ISO gain strictly at +2 EV (4x baseIso) so shadows stay clean without ISO blowup.
            // - Never pad remaining stops with extra digital POST_RAW_SENSITIVITY_BOOST above basePostRawBoost
            //   (digital boost adds zero shadow photons and clips highlights); let achieved +EV cap naturally.
            // - If user manually set a slower shutter (> 1/10s), keep that shutter and apply up to +2 EV pure ISO.
            val userSlowNs = manualSlowShutterNs?.takeIf { it > 100_000_000L }?.coerceIn(minExp, maxExp)
            val snappedExp = if (userSlowNs != null) {
                userSlowNs
            } else {
                // Round 111 Smart Multi-Phone Handheld +EV Shutter Cap:
                // - OIS wide/main: 1/15s (66.7ms) — sharper than 100ms while preserving >2x photon SNR
                // - No-OIS (e.g. ultrawide/budget phones) or telephoto (>=55mm eq): 1/20s (50ms)
                // - Respect Stage-2 calibrated HAL silent shutter cap (halMaxExpMs) so we compensate
                //   with analog ISO instead of losing shadow EV to an unannounced HAL clamp.
                val lensCapNs = if (!activeOisSupported || activeFocal35mm >= 55.0) {
                    50_000_000L
                } else {
                    66_666_667L
                }
                val halCapNs = if (activeHalMaxExpMs > 5.0) {
                    (activeHalMaxExpMs * 1_000_000.0).roundToLong().coerceAtLeast(minExp)
                } else {
                    Long.MAX_VALUE
                }
                val smartCapNs = min(lensCapNs, halCapNs).coerceAtLeast(baseExpNs)
                val handheldMaxExp = min(maxExp, smartCapNs).coerceAtLeast(minExp)
                val rawExp = (baseExpNs.toDouble() * factor).roundToLong().coerceIn(minExp, handheldMaxExp)
                snapShutterForAntibanding(rawExp, minExp, handheldMaxExp)
            }
            val maxAllowedIso = min(maxIso, (baseIso.toDouble() * 4.0).roundToInt().coerceAtLeast(minIso))
            val keepBoost = basePostRawBoost.coerceIn(minBoost, maxBoost)
            val keepBoostScale = keepBoost.toDouble() / 100.0
            val finalIso = (targetProd / (snappedExp.toDouble() * keepBoostScale))
                .roundToInt()
                .coerceIn(minIso, maxAllowedIso)
            Triple(snappedExp, finalIso, keepBoost)
        }
    }

    private fun matchEarlyImagesForTimestampLocked(ts: Long) {
        if (hdrBurstIsJpeg) {
            if (hdrBurstJpegByTs.containsKey(ts)) return
            val it = hdrBurstEarlyJpegs.iterator()
            while (it.hasNext()) {
                val cand = it.next()
                if (abs(cand.timestamp - ts) <= 15_000_000L) {
                    hdrBurstJpegByTs[ts] = cand
                    it.remove()
                    break
                }
            }
            return
        }
        if (hdrBurstImagesByTs.containsKey(ts)) return
        val it = hdrBurstEarlyImages.iterator()
        while (it.hasNext()) {
            val cand = it.next()
            if (abs(cand.timestamp - ts) <= 5_000_000L) {
                hdrBurstImagesByTs[ts] = cand
                it.remove()
                break
            }
        }
    }

    private fun tryFinishHdrBurstLocked(forceTimeout: Boolean = false) {
        if (!hdrBurstWaiting.get()) return
        val matchedCount = if (hdrBurstIsJpeg) {
            val tsMatched = hdrBurstTargetTimestamps.count { ts ->
                hdrBurstJpegByTs.containsKey(ts) && hdrBurstResultsByTs.containsKey(ts)
            }
            // Some LEGACY HALs report JPEG Image.timestamp in a different clock domain than SENSOR_TIMESTAMP;
            // count total received JPEGs once all TotalCaptureResults have arrived.
            val totalJpegs = hdrBurstJpegByTs.size + hdrBurstEarlyJpegs.size
            if (hdrBurstResultsByTs.size >= hdrBurstExpected && totalJpegs >= hdrBurstExpected) {
                hdrBurstExpected
            } else {
                tsMatched
            }
        } else {
            hdrBurstTargetTimestamps.count { ts ->
                hdrBurstImagesByTs.containsKey(ts) && hdrBurstResultsByTs.containsKey(ts)
            }
        }
        val ready = forceTimeout || (hdrBurstExpected <= 0) || (matchedCount >= hdrBurstExpected)
        if (!ready) return

        val customHook = hdrBurstCustomFinishHook
        if (customHook != null) {
            hdrBurstCustomFinishHook = null
            customHook.invoke(forceTimeout)
            return
        }

        hdrBurstWaiting.set(false)
        priorityAeWaitingApply = false
        priorityAeConfirmedTs = 0L
        priorityAeLastStepMs = 0L
        hdrBurstTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        hdrBurstTimeoutRunnable = null

        val isJpegBurst = hdrBurstIsJpeg
        val baseFrames = hdrBurstBaseFrames.toList()
        val orderedTs = hdrBurstTargetTimestamps.sorted()
        val imgsByTs = hdrBurstImagesByTs.toMap()
        val jpegsByTs = hdrBurstJpegByTs.toMap()
        val earlyJpegs = hdrBurstEarlyJpegs.toList()
        val plannedExpByTs = hdrBurstPlannedExpByTs.toMap()
        val plannedExpList = hdrBurstPlannedExpList
        val resByTs = hdrBurstResultsByTs.toMap()
        val cb = hdrBurstCallback
        val includeGps = hdrBurstIncludeGps
        val extendStops = hdrBurstExtendStops
        val captureMs = hdrBurstCaptureMs.takeIf { it > 0L } ?: System.currentTimeMillis()
        val chars = activeStillChars ?: activeChars

        hdrBurstIsJpeg = false
        hdrBurstBaseFrames = mutableListOf()
        hdrBurstTargetTimestamps = mutableSetOf()
        hdrBurstImagesByTs = mutableMapOf()
        hdrBurstJpegByTs = mutableMapOf()
        hdrBurstEarlyJpegs.clear()
        hdrBurstPlannedExpByTs = mutableMapOf()
        hdrBurstPlannedExpList = emptyList()
        hdrBurstResultsByTs = mutableMapOf()
        hdrBurstEarlyImages.clear()
        hdrBurstCallback = null

        val hadFlashBurst = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn
        val frozenBurstNeutral = (if (hadFlashBurst) {
            flashCaptureNeutral ?: flashMeasuredNeutral ?: lastPreviewNeutral
        } else {
            lastPreviewNeutral
        })?.clone()
        val frozenBurstAwbGains = (if (hadFlashBurst) {
            flashCaptureAwbGains ?: flashMeasuredAwbGains ?: lastPreviewAwbGains
        } else {
            lastPreviewAwbGains
        })?.clone()
        val frozenBurstNeutralIsPhys = if (hadFlashBurst) {
            when {
                flashCaptureNeutral != null -> flashCaptureNeutralIsPhysical
                flashMeasuredNeutral != null -> flashMeasuredNeutralIsPhysical
                else -> lastPreviewNeutralIsPhysical
            }
        } else {
            lastPreviewNeutralIsPhysical
        }
        if (hadFlashBurst) {
            android.util.Log.i(
                "PhotonFlash",
                "Frozen flash HDR WB neutral=${frozenBurstNeutral?.joinToString(",") { String.format(Locale.US, "%.4f", it) } ?: "null"} " +
                    "(capture=${flashCaptureNeutral != null}, measured=${flashMeasuredNeutral != null})",
            )
        }
        flashCaptureActive = false
        flashTorchActive = false
        flashResidualTorchFrames = 0
        flashTorchForceOffRetries = 0
        if (hadFlashBurst) {
            setAuxTorchLocked(false, force = true)
        }
        flashWarmupSkipLitFrames = 0
        flashWarmupWaitFrames = 0
        flashCaptureMinSensorTs = 0L
        activeFlashCaptureTag = null
        if (flashPrepState == FlashPrepState.READY) {
            clearLockedAeSnapshot()
        }
        capturingNow.set(false)
        tapLockChangeStreak = 0
        activity.runOnUiThread {
            try { channel.invokeMethod("onCaptureExposed", null) } catch (_: Exception) {}
        }
        cameraHandler?.post {
            if (hadFlashBurst) {
                setAuxTorchLocked(false, force = true)
                submitExplicitFlashOffFrame(stopRepeatingFirst = true)
            }
            if (flashPrepState == FlashPrepState.READY) {
                clearLockedAeSnapshot()
                updateRepeatingPreview(triggerAf = false)
            } else if (manualShutterNs == null &&
                manualIso == null &&
                lockMode != AfAeLockMode.AUTO &&
                lockedAeHoldActive &&
                !lockedAeUseManualHold
            ) {
                // Fallback for extreme-dark extended ISO where manual AE_MODE_OFF cannot reach HAL ISO:
                // briefly unlock & re-lock AE so HAL does not latch the HDR bracket exposure.
                remeterAndLock(permanent = (lockMode == AfAeLockMode.PERMANENT), triggerAf = false)
            } else {
                updateRepeatingPreview(triggerAf = false)
            }
        }

        if (cb == null || chars == null) return

        if (isJpegBurst) {
            val pairedJpegs = mutableListOf<Triple<CapturedJpegFrame, TotalCaptureResult?, Double>>()
            val unmatchedRes = mutableListOf<Pair<TotalCaptureResult?, Double>>()
            for ((idx, ts) in orderedTs.withIndex()) {
                val jf = jpegsByTs[ts]
                val resF = resByTs[ts]
                val planned = plannedExpByTs[ts] ?: plannedExpList.getOrNull(idx) ?: 1.0
                if (jf != null) {
                    pairedJpegs.add(Triple(jf, resF, planned))
                } else {
                    unmatchedRes.add(Pair(resF, planned))
                }
            }
            // FIFO fallback for LEGACY HALs whose JPEG timestamp clock differs from SENSOR_TIMESTAMP
            if (earlyJpegs.isNotEmpty()) {
                for ((i, jf) in earlyJpegs.withIndex()) {
                    val resPair = unmatchedRes.getOrNull(i)
                    val planned = resPair?.second ?: plannedExpList.getOrNull(pairedJpegs.size) ?: 1.0
                    pairedJpegs.add(Triple(jf, resPair?.first, planned))
                }
            }
            android.util.Log.i(
                "PhotonHDR",
                "JPEG HDR burst finished (timeout=$forceTimeout): paired=${pairedJpegs.size}/${orderedTs.size} (earlyFallback=${earlyJpegs.size})",
            )
            if (pairedJpegs.isEmpty()) {
                cb.invoke(null, "JPEG HDR burst produced no frames")
                return
            }
            dispatchMultiFrameJpegWriteAsync(
                frames = pairedJpegs.take(10),
                cb = cb,
                chars = chars,
                hdrExtendStops = extendStops,
                captureTimestampMs = captureMs,
            )
            return
        }

        // Strictly pair ONLY exact timestamp-matched bracket images with their own TotalCaptureResult
        val allFrames = mutableListOf<Pair<ZslRawFrame, TotalCaptureResult>>()
        allFrames.addAll(baseFrames)
        for (ts in orderedTs) {
            val imgF = imgsByTs[ts]
            val resF = resByTs[ts]
            if (imgF != null && resF != null) {
                allFrames.add(Pair(imgF, resF))
            }
        }
        android.util.Log.i(
            "PhotonHDR",
            "HDR burst finished (timeout=$forceTimeout): baseZsl=${baseFrames.size}, matchedBrackets=${allFrames.size - baseFrames.size}/${orderedTs.size}, total=${allFrames.size}",
        )

        if (allFrames.isEmpty()) {
            cb.invoke(null, "HDR burst produced no RAW frames")
            return
        }
        dispatchMultiFrameRawWriteAsync(
            frames = allFrames.take(10),
            cb = cb,
            chars = chars,
            includeGps = includeGps,
            hdrExtendStops = extendStops,
            captureTimestampMs = captureMs,
            previewNeutralOverride = frozenBurstNeutral,
            previewAwbGainsOverride = frozenBurstAwbGains,
            previewNeutralIsPhysicalOverride = frozenBurstNeutralIsPhys,
        )
    }

    fun capturePhoto(
        includeGps: Boolean,
        hdrEnabled: Boolean = true,
        hdrExtendStops: Int = 6,
        result: MethodChannel.Result,
    ) {
        val handler = cameraHandler
        if (handler == null || cameraDevice == null || captureSession == null || stillReader == null) {
            result.error("NOT_READY", "Camera is not open", null)
            return
        }
        if (!capturingNow.compareAndSet(false, true)) {
            if (System.currentTimeMillis() - captureStartedMs > 8000L) {
                capturingNow.set(true)
            } else {
                result.error("BUSY", "Capture already in progress", null)
                return
            }
        }
        val shotTimestampMs = System.currentTimeMillis()
        captureStartedMs = shotTimestampMs
        handler.post {
            try {
                val cbWrapper: (Map<String, Any?>?, String?) -> Unit = { payload, err ->
                    activity.runOnUiThread {
                        if (payload != null) {
                            result.success(payload)
                        } else {
                            result.error("CAPTURE_ERROR", err ?: "Capture failed", null)
                        }
                    }
                }

                fun executeCaptureBody() {
                // Multi-frame HDR + Denoise path (Scheme A Target: 6 RAW frames = 4x 0-EV + 2 smart HDR brackets)
                if (hdrEnabled && activeSupportsRaw) {
                    val chars = activeStillChars ?: activeChars
                    val device = cameraDevice
                    val session = captureSession
                    if (chars != null && device != null && session != null) {
                        val zslFrames = if (!isZslRingActive()) {
                            emptyList()
                        } else if (flashCaptureActive) {
                            if (flashCaptureMinSensorTs > 0L) {
                                popMatchedZslFrames(4, minSensorTs = flashCaptureMinSensorTs)
                            } else {
                                emptyList()
                            }
                        } else {
                            popMatchedZslFrames(4)
                        }
                        // Free unused ZSL ring frames immediately before bracket allocation to curb peak RAM
                        if (isZslRingActive()) {
                            clearZslRing()
                        }
                        val baseRes = zslFrames.firstOrNull()?.second ?: lastPreviewCaptureResult
                        val (effExpMinHdr, effExpMaxHdr) = resolveEffectiveExposureRange()
                        val (effIsoMinHdr, effIsoMaxTotalHdr) = resolveEffectiveIsoRange()
                        val manualSlowShutterNs = (manualShutterNs
                            ?: if (manualIso != null && priorityAeSolvedCaptureExpNs > 100_000_000L) priorityAeSolvedCaptureExpNs else null)
                            ?.takeIf { it > 100_000_000L }
                            ?.coerceIn(effExpMinHdr, effExpMaxHdr)
                        var baseExpNs = baseRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                            ?: lastAeExposureNs.coerceAtLeast(1_000_000L)
                        var baseIso = baseRes?.get(CaptureResult.SENSOR_SENSITIVITY)
                            ?: lastAeIso.coerceAtLeast(50)
                        var baseBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                            (baseRes?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: lastAePostRawBoost)
                                .coerceIn(100, 1600)
                        } else 100
                        if (flashCaptureActive && flashMeasuredExposureNs > 0L && flashMeasuredIso > 0) {
                            baseExpNs = flashMeasuredExposureNs.coerceIn(effExpMinHdr, effExpMaxHdr)
                            baseIso = flashMeasuredIso.coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                            baseBoost = flashMeasuredPostRawBoost.coerceIn(100, 1600)
                        }
                        // When user manually set a slow shutter (> 1/10s), preview caps exposure at 1/10s
                        // and ZSL is disabled; resolve the true manual still-capture base exposure instead
                        // of inheriting the preview-capped 100ms frame.
                        if (manualSlowShutterNs != null) {
                            baseExpNs = manualSlowShutterNs
                            val isoRangeHdr = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                            val boostRangeHdr = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                                chars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                            } else null
                            val desiredTotalIso = if (manualIso != null && manualIso!! > 0) {
                                manualIso!!.coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                            } else {
                                (currentTargetManualProduct() / baseExpNs.toDouble())
                                    .roundToInt()
                                    .coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                            }
                            val hwIsoMin = isoRangeHdr?.lower ?: effIsoMinHdr
                            val hwIsoMax = isoRangeHdr?.upper ?: effIsoMaxTotalHdr
                            baseIso = desiredTotalIso.coerceIn(hwIsoMin, hwIsoMax)
                            val overflowBoost = if (desiredTotalIso > baseIso && baseIso > 0) {
                                ((desiredTotalIso.toDouble() / baseIso.toDouble()) * 100.0).roundToInt()
                            } else 100
                            baseBoost = if (boostRangeHdr != null) {
                                overflowBoost.coerceIn(boostRangeHdr.lower, boostRangeHdr.upper)
                            } else {
                                overflowBoost.coerceIn(100, 1600)
                            }
                        }
                        val clampedStops = hdrExtendStops.coerceIn(1, 10)

                        // If shutter fired while AE is locked before 380ms remeterAndLock settled,
                        // latch the exact pre-burst locked exposure now so post-burst preview restores it cleanly.
                        if (manualShutterNs == null &&
                            manualIso == null &&
                            lockMode != AfAeLockMode.AUTO &&
                            flashPrepState != FlashPrepState.READY &&
                            !flashCaptureActive
                        ) {
                            cancelSplitAeRelock()
                            // Activate manual AE_MODE_OFF hold strictly across HDR captureBurst recovery
                            // so HAL cannot latch the +EV bracket onto AE_LOCK after burst finishes.
                            latchLockedAeSnapshot(baseExpNs, baseIso, baseBoost, useManualHold = true)
                        }

                        // Balanced stepped HDR bracket strategy (always includes a +EV shadow boost frame):
                        // Across 1..10 EV, cap each underexposure (-EV) jump to at most 4 stops for smooth
                        // highlight roll-off without banding or midtone noise cliffs:
                        // - 1..4 EV -> 1 under frame  (e.g. 4 EV: [-4])
                        // - 5..8 EV -> 2 under frames (e.g. 6 EV: [-3, -6], 8 EV: [-4, -8])
                        // - 9..10 EV -> 3 under frames (9 EV: [-3, -6, -9], 10 EV: [-3, -7, -10])
                        val bracketSpecs = mutableListOf<Triple<Long, Int, Int>>()
                        val plusStops = min(clampedStops, 4)
                        bracketSpecs.add(computeBracketExposureSpec(baseExpNs, baseIso, plusStops, chars, baseBoost, manualSlowShutterNs))
                        val underCount = ((clampedStops + 3) / 4).coerceAtLeast(1)
                        val underStopsList = (1..underCount)
                            .map { k -> ((clampedStops * k + underCount / 2) / underCount).coerceIn(1, clampedStops) }
                            .distinct()
                        for (uStops in underStopsList) {
                            bracketSpecs.add(computeBracketExposureSpec(baseExpNs, baseIso, -uStops, chars, baseBoost, manualSlowShutterNs))
                        }

                        fun buildRawBracketReq(expNs: Long, iso: Int, postRawBoost: Int = 100): CaptureRequest {
                            val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                            req.addTarget(stillReader!!.surface)
                            applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                            req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
                            req.set(CaptureRequest.SENSOR_EXPOSURE_TIME, expNs)
                            req.set(CaptureRequest.SENSOR_SENSITIVITY, iso)
                            // Round 115: Override SENSOR_FRAME_DURATION per bracket frame so short -EV
                            // frames never inherit a slow manual shutter's 500ms+ frame duration.
                            try {
                                req.set(CaptureRequest.SENSOR_FRAME_DURATION, max(expNs, 33_333_333L))
                            } catch (_: Exception) {}
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                                val boostRange = chars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
                                val clampedBoost = if (boostRange != null) {
                                    postRawBoost.coerceIn(boostRange.lower, boostRange.upper)
                                } else {
                                    postRawBoost.coerceIn(100, 1600)
                                }
                                try { req.set(CaptureRequest.CONTROL_POST_RAW_SENSITIVITY_BOOST, clampedBoost) } catch (_: Exception) {}
                            }
                            applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, true)
                            try { req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF) } catch (_: Exception) {}
                            try { req.set(CaptureRequest.COLOR_CORRECTION_ABERRATION_MODE, CameraMetadata.COLOR_CORRECTION_ABERRATION_MODE_OFF) } catch (_: Exception) {}
                            try { req.set(CaptureRequest.HOT_PIXEL_MODE, CameraMetadata.HOT_PIXEL_MODE_FAST) } catch (_: Exception) {}
                            return req.build()
                        }

                        val burstReqs = mutableListOf<CaptureRequest>()
                        // Round 114: Strictly enforce 4 standard 0-EV frames (4x 0-EV + 1x +EV + 1..3x -EV)
                        // whether ZSL is active or non-ZSL fallback capture is used.
                        val targetBaseCount = 4
                        val missingBaseCount = (targetBaseCount - zslFrames.size).coerceAtLeast(0)
                        for (i in 0 until missingBaseCount) {
                            burstReqs.add(buildRawBracketReq(baseExpNs, baseIso, baseBoost))
                        }
                        for ((bExp, bIso, bBoost) in bracketSpecs) {
                            burstReqs.add(buildRawBracketReq(bExp, bIso, bBoost))
                        }

                        synchronized(hdrBurstLock) {
                            hdrBurstIsJpeg = false
                            hdrBurstJpegByTs = mutableMapOf()
                            hdrBurstEarlyJpegs.clear()
                            hdrBurstPlannedExpByTs = mutableMapOf()
                            hdrBurstPlannedExpList = emptyList()
                            hdrBurstBaseFrames = zslFrames.map { Pair(it.first, it.second) }.toMutableList()
                            hdrBurstTargetTimestamps = mutableSetOf()
                            hdrBurstImagesByTs = mutableMapOf()
                            hdrBurstResultsByTs = mutableMapOf()
                            hdrBurstEarlyImages.clear()
                            hdrBurstExpected = burstReqs.size
                            hdrBurstIncludeGps = includeGps
                            hdrBurstExtendStops = clampedStops
                            hdrBurstCaptureMs = shotTimestampMs
                            hdrBurstCallback = cbWrapper
                            hdrBurstWaiting.set(true)
                        }

                        val timeoutRun = Runnable {
                            synchronized(hdrBurstLock) {
                                tryFinishHdrBurstLocked(forceTimeout = true)
                            }
                        }
                        hdrBurstTimeoutRunnable = timeoutRun
                        // Pause repeating RAW_SENSOR ZSL frames during burst so preview frames
                        // cannot starve the RAW ImageReader or evict night long-exposure brackets.
                        // Round 115: For slow-shutter bursts (> 100ms), stop repeating completely instead of
                        // submitting a 100ms preview request, avoiding HAL pipeline mode-switch stalls.
                        if (baseExpNs > 100_000_000L) {
                            try { session.stopRepeating() } catch (_: Exception) {}
                        } else {
                            pauseZslRawForBurst()
                        }
                        val totalBurstExpMs = (missingBaseCount.toLong() * (baseExpNs / 1_000_000L)) +
                            bracketSpecs.sumOf { it.first / 1_000_000L }
                        val dynamicTimeoutMs = max(3500L, totalBurstExpMs * 2L + 2200L)
                        handler.postDelayed(timeoutRun, dynamicTimeoutMs)

                        session.captureBurst(burstReqs, object : CameraCaptureSession.CaptureCallback() {
                            override fun onCaptureStarted(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                timestamp: Long,
                                frameNumber: Long,
                            ) {
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get()) {
                                        hdrBurstTargetTimestamps.add(timestamp)
                                        matchEarlyImagesForTimestampLocked(timestamp)
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }

                            override fun onCaptureCompleted(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                captureResult: TotalCaptureResult,
                            ) {
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get()) {
                                        val ts = captureResult.get(CaptureResult.SENSOR_TIMESTAMP)
                                        if (ts != null) {
                                            hdrBurstTargetTimestamps.add(ts)
                                            hdrBurstResultsByTs[ts] = captureResult
                                            matchEarlyImagesForTimestampLocked(ts)
                                        }
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }

                            override fun onCaptureFailed(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                failure: android.hardware.camera2.CaptureFailure,
                            ) {
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get()) {
                                        hdrBurstExpected = (hdrBurstExpected - 1).coerceAtLeast(0)
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }
                        }, handler)
                        return
                    }
                } else if (hdrEnabled && !activeSupportsRaw) {
                    // Round 149: Non-RAW lens multi-frame JPEG HDR burst -> Bayer Float32 .pmdng
                    // Strictly keeps the exact standard frame allocation: 4x 0EV + 1x +EV + 1..3x -EV.
                    val chars = activeStillChars ?: activeChars
                    val device = cameraDevice
                    val session = captureSession
                    val reader = stillReader
                    if (chars != null && device != null && session != null && reader != null) {
                        val clampedStops = hdrExtendStops.coerceIn(1, 10)
                        val plusStops = min(clampedStops, 4)
                        val underCount = ((clampedStops + 3) / 4).coerceAtLeast(1)
                        val underStopsList = (1..underCount)
                            .map { k -> ((clampedStops * k + underCount / 2) / underCount).coerceIn(1, clampedStops) }
                            .distinct()
                        val targetBaseCount = 4
                        val captureOrient = computeCaptureOrientationDeg()

                        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                        val hwLevel = chars.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)
                            ?: CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY
                        val canUseManualExp = expRange != null &&
                            isoRange != null &&
                            hwLevel != CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY

                        val burstReqs = mutableListOf<CaptureRequest>()
                        val plannedExpProducts = mutableListOf<Double>()
                        var totalBurstExpMs = 0L

                        if (canUseManualExp) {
                            val baseRes = lastPreviewCaptureResult
                            val (effExpMinHdr, effExpMaxHdr) = resolveEffectiveExposureRange()
                            val (effIsoMinHdr, effIsoMaxTotalHdr) = resolveEffectiveIsoRange()
                            val manualSlowShutterNs = (manualShutterNs
                                ?: if (manualIso != null && priorityAeSolvedCaptureExpNs > 100_000_000L) priorityAeSolvedCaptureExpNs else null)
                                ?.takeIf { it > 100_000_000L }
                                ?.coerceIn(effExpMinHdr, effExpMaxHdr)
                            var baseExpNs = baseRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                                ?: lastAeExposureNs.coerceAtLeast(1_000_000L)
                            var baseIso = baseRes?.get(CaptureResult.SENSOR_SENSITIVITY)
                                ?: lastAeIso.coerceAtLeast(50)
                            val baseBoost = 100
                            if (flashCaptureActive && flashMeasuredExposureNs > 0L && flashMeasuredIso > 0) {
                                baseExpNs = flashMeasuredExposureNs.coerceIn(effExpMinHdr, effExpMaxHdr)
                                baseIso = flashMeasuredIso.coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                            }
                            if (manualSlowShutterNs != null) {
                                baseExpNs = manualSlowShutterNs
                                val desiredTotalIso = if (manualIso != null && manualIso!! > 0) {
                                    manualIso!!.coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                                } else {
                                    (currentTargetManualProduct() / baseExpNs.toDouble())
                                        .roundToInt()
                                        .coerceIn(effIsoMinHdr, effIsoMaxTotalHdr)
                                }
                                baseIso = desiredTotalIso.coerceIn(isoRange!!.lower, isoRange.upper)
                            }

                            if (manualShutterNs == null &&
                                manualIso == null &&
                                lockMode != AfAeLockMode.AUTO &&
                                flashPrepState != FlashPrepState.READY &&
                                !flashCaptureActive
                            ) {
                                cancelSplitAeRelock()
                                latchLockedAeSnapshot(baseExpNs, baseIso, baseBoost, useManualHold = true)
                            }

                            // Order fast -EV frames right after 4x 0EV and put slower +EV last so
                            // all 0EV + highlight frames stay tightly clustered in time for alignment.
                            val bracketSpecs = mutableListOf<Triple<Long, Int, Int>>()
                            for (uStops in underStopsList) {
                                bracketSpecs.add(computeBracketExposureSpec(baseExpNs, baseIso, -uStops, chars, baseBoost, manualSlowShutterNs))
                            }
                            bracketSpecs.add(computeBracketExposureSpec(baseExpNs, baseIso, plusStops, chars, baseBoost, manualSlowShutterNs))

                            fun buildJpegManualBracketReq(expNs: Long, iso: Int): CaptureRequest {
                                // Round 155: Use TEMPLATE_PREVIEW (bypassing OEM per-frame STILL_CAPTURE
                                // snapshot pipeline flush/serialization that stalls 200-450ms per JPEG frame
                                // even at fast 1/500s shutters), falling back to TEMPLATE_STILL_CAPTURE only
                                // if the device rejects preview template for JPEG output.
                                val req = try {
                                    device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                                } catch (_: Exception) {
                                    device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                                }
                                req.addTarget(reader.surface)
                                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                                applyCamera2OpticalAndStatsRequests(req, chars, false)
                                req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
                                req.set(CaptureRequest.SENSOR_EXPOSURE_TIME, expNs)
                                req.set(CaptureRequest.SENSOR_SENSITIVITY, iso)
                                if (expNs > 33_333_333L) {
                                    try { req.set(CaptureRequest.SENSOR_FRAME_DURATION, expNs) } catch (_: Exception) {}
                                }
                                try { req.set(CaptureRequest.CONTROL_AWB_LOCK, true) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.CONTROL_SCENE_MODE, CameraMetadata.CONTROL_SCENE_MODE_DISABLED) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.CONTROL_EFFECT_MODE, CameraMetadata.CONTROL_EFFECT_MODE_OFF) } catch (_: Exception) {}
                                try {
                                    val availEdge = chars.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES)
                                    when {
                                        availEdge?.contains(CameraMetadata.EDGE_MODE_OFF) == true ->
                                            req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF)
                                        availEdge?.contains(CameraMetadata.EDGE_MODE_FAST) == true ->
                                            req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_FAST)
                                    }
                                } catch (_: Exception) {}
                                // Round 154: Use FAST/MINIMAL NR on multi-frame JPEG HDR bursts so OEM HALs
                                // do not run slow per-frame MFNR (150-350ms/frame stall that ruins burst speed
                                // and handheld multi-frame alignment).
                                try {
                                    val availNr = chars.get(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES)
                                    when {
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_FAST) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_FAST)
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL)
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_OFF) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF)
                                    }
                                } catch (_: Exception) {}
                                try { req.set(CaptureRequest.COLOR_CORRECTION_ABERRATION_MODE, CameraMetadata.COLOR_CORRECTION_ABERRATION_MODE_FAST) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.HOT_PIXEL_MODE, CameraMetadata.HOT_PIXEL_MODE_FAST) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.JPEG_QUALITY, 95.toByte()) } catch (_: Exception) {}
                                req.set(CaptureRequest.JPEG_ORIENTATION, captureOrient)
                                val prod = (expNs.toDouble() / 1_000_000_000.0) * iso.toDouble()
                                req.setTag(prod)
                                return req.build()
                            }

                            val baseProd = (baseExpNs.toDouble() / 1_000_000_000.0) * baseIso.toDouble()
                            for (i in 0 until targetBaseCount) {
                                burstReqs.add(buildJpegManualBracketReq(baseExpNs, baseIso))
                                plannedExpProducts.add(baseProd)
                                totalBurstExpMs += baseExpNs / 1_000_000L
                            }
                            for ((bExp, bIso, _) in bracketSpecs) {
                                burstReqs.add(buildJpegManualBracketReq(bExp, bIso))
                                plannedExpProducts.add((bExp.toDouble() / 1_000_000_000.0) * bIso.toDouble())
                                totalBurstExpMs += bExp / 1_000_000L
                            }
                        } else {
                            // AE-compensation fallback for LEGACY / non-manual lenses: still 4x 0EV + 1x +EV + 1..3x -EV
                            val aeRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
                            val aeStepRat = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)
                            val evStep = aeStepRat?.toDouble()?.takeIf { it > 1e-4 } ?: (1.0 / 3.0)
                            val minComp = aeRange?.lower ?: -12
                            val maxComp = aeRange?.upper ?: 12
                            val baseComp = resolveEffectiveEvSteps().coerceIn(minComp, maxComp)

                            fun buildJpegAeBracketReq(compSteps: Int): CaptureRequest {
                                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                                req.addTarget(reader.surface)
                                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                                applyCamera2OpticalAndStatsRequests(req, chars, false)
                                req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
                                try { req.set(CaptureRequest.CONTROL_AE_LOCK, false) } catch (_: Exception) {}
                                req.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, compSteps)
                                try { req.set(CaptureRequest.CONTROL_AWB_LOCK, true) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.CONTROL_SCENE_MODE, CameraMetadata.CONTROL_SCENE_MODE_DISABLED) } catch (_: Exception) {}
                                try { req.set(CaptureRequest.CONTROL_EFFECT_MODE, CameraMetadata.CONTROL_EFFECT_MODE_OFF) } catch (_: Exception) {}
                                try {
                                    val availEdge = chars.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES)
                                    when {
                                        availEdge?.contains(CameraMetadata.EDGE_MODE_OFF) == true ->
                                            req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF)
                                        availEdge?.contains(CameraMetadata.EDGE_MODE_FAST) == true ->
                                            req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_FAST)
                                    }
                                } catch (_: Exception) {}
                                try {
                                    val availNr = chars.get(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES)
                                    when {
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_FAST) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_FAST)
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL)
                                        availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_OFF) == true ->
                                            req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF)
                                    }
                                } catch (_: Exception) {}
                                try { req.set(CaptureRequest.JPEG_QUALITY, 95.toByte()) } catch (_: Exception) {}
                                req.set(CaptureRequest.JPEG_ORIENTATION, captureOrient)
                                val relEv = (compSteps - baseComp) * evStep
                                req.setTag(Math.pow(2.0, relEv))
                                return req.build()
                            }

                            for (i in 0 until targetBaseCount) {
                                burstReqs.add(buildJpegAeBracketReq(baseComp))
                                plannedExpProducts.add(1.0)
                            }
                            val plusComp = (baseComp + (plusStops / evStep).roundToInt()).coerceIn(minComp, maxComp)
                            burstReqs.add(buildJpegAeBracketReq(plusComp))
                            plannedExpProducts.add(Math.pow(2.0, (plusComp - baseComp) * evStep))
                            for (uStops in underStopsList) {
                                val minusComp = (baseComp - (uStops / evStep).roundToInt()).coerceIn(minComp, maxComp)
                                burstReqs.add(buildJpegAeBracketReq(minusComp))
                                plannedExpProducts.add(Math.pow(2.0, (minusComp - baseComp) * evStep))
                            }
                            totalBurstExpMs = burstReqs.size * 120L
                        }

                        synchronized(hdrBurstLock) {
                            hdrBurstIsJpeg = true
                            hdrBurstBaseFrames = mutableListOf()
                            hdrBurstTargetTimestamps = mutableSetOf()
                            hdrBurstImagesByTs = mutableMapOf()
                            hdrBurstJpegByTs = mutableMapOf()
                            hdrBurstEarlyImages.clear()
                            hdrBurstEarlyJpegs.clear()
                            hdrBurstResultsByTs = mutableMapOf()
                            hdrBurstPlannedExpByTs = mutableMapOf()
                            hdrBurstPlannedExpList = plannedExpProducts.toList()
                            hdrBurstExpected = burstReqs.size
                            hdrBurstIncludeGps = includeGps
                            hdrBurstExtendStops = clampedStops
                            hdrBurstCaptureMs = shotTimestampMs
                            hdrBurstCallback = cbWrapper
                            hdrBurstWaiting.set(true)
                        }

                        val timeoutRun = Runnable {
                            synchronized(hdrBurstLock) {
                                tryFinishHdrBurstLocked(forceTimeout = true)
                            }
                        }
                        hdrBurstTimeoutRunnable = timeoutRun
                        // Round 155: Pause repeating preview during the short JPEG manual burst so
                        // HAL does not interleave preview transition frames between bracket exposures.
                        try { session.stopRepeating() } catch (_: Exception) {}
                        val burstSubmitNs = System.nanoTime()
                        val startedOffsetsMs = mutableListOf<Long>()
                        val completedOffsetsMs = mutableListOf<Long>()
                        val dynamicTimeoutMs = max(4500L, totalBurstExpMs * 2L + 2800L)
                        handler.postDelayed(timeoutRun, dynamicTimeoutMs)

                        session.captureBurst(burstReqs, object : CameraCaptureSession.CaptureCallback() {
                            override fun onCaptureStarted(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                timestamp: Long,
                                frameNumber: Long,
                            ) {
                                val offMs = (System.nanoTime() - burstSubmitNs) / 1_000_000L
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                        startedOffsetsMs.add(offMs)
                                        hdrBurstTargetTimestamps.add(timestamp)
                                        (request.tag as? Double)?.let { hdrBurstPlannedExpByTs[timestamp] = it }
                                        matchEarlyImagesForTimestampLocked(timestamp)
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }

                            override fun onCaptureCompleted(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                captureResult: TotalCaptureResult,
                            ) {
                                val offMs = (System.nanoTime() - burstSubmitNs) / 1_000_000L
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                        completedOffsetsMs.add(offMs)
                                        if (completedOffsetsMs.size == hdrBurstExpected) {
                                            android.util.Log.i(
                                                "PhotonHDR",
                                                "JPEG burst timing: count=${burstReqs.size}, plannedExpMs=$totalBurstExpMs, " +
                                                    "startedMs=$startedOffsetsMs, completedMs=$completedOffsetsMs",
                                            )
                                        }
                                        val ts = captureResult.get(CaptureResult.SENSOR_TIMESTAMP)
                                            ?: hdrBurstTargetTimestamps.lastOrNull()
                                        if (ts != null) {
                                            hdrBurstTargetTimestamps.add(ts)
                                            hdrBurstResultsByTs[ts] = captureResult
                                            (request.tag as? Double)?.let { hdrBurstPlannedExpByTs.putIfAbsent(ts, it) }
                                            matchEarlyImagesForTimestampLocked(ts)
                                        }
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }

                            override fun onCaptureFailed(
                                session: CameraCaptureSession,
                                request: CaptureRequest,
                                failure: android.hardware.camera2.CaptureFailure,
                            ) {
                                synchronized(hdrBurstLock) {
                                    if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                        hdrBurstExpected = (hdrBurstExpected - 1).coerceAtLeast(0)
                                        tryFinishHdrBurstLocked()
                                    }
                                }
                            }
                        }, handler)
                        return
                    }
                }

                // Scheme B Fast Path: Zero-Shutter-Lag RAW Ring Buffer (~0ms shutter lag!)
                if (isZslRingActive() && (!flashCaptureActive || flashCaptureMinSensorTs > 0L)) {
                    val matched = popMatchedZslFrame(
                        minSensorTs = if (flashCaptureActive) flashCaptureMinSensorTs else 0L,
                    )
                    if (matched != null) {
                        val (zslFrame, zslRes, ageMs) = matched
                        lastZslCaptureHit = true
                        lastZslCaptureAgeMs = ageMs
                        val hadFlashZsl = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn
                        val frozenZslNeutral = (if (hadFlashZsl) {
                            flashCaptureNeutral ?: flashMeasuredNeutral ?: lastPreviewNeutral
                        } else {
                            lastPreviewNeutral
                        })?.clone()
                        val frozenZslAwbGains = (if (hadFlashZsl) {
                            flashCaptureAwbGains ?: flashMeasuredAwbGains ?: lastPreviewAwbGains
                        } else {
                            lastPreviewAwbGains
                        })?.clone()
                        val frozenZslNeutralIsPhys = if (hadFlashZsl) {
                            when {
                                flashCaptureNeutral != null -> flashCaptureNeutralIsPhysical
                                flashMeasuredNeutral != null -> flashMeasuredNeutralIsPhysical
                                else -> lastPreviewNeutralIsPhysical
                            }
                        } else {
                            lastPreviewNeutralIsPhysical
                        }
                        if (flashCaptureActive) {
                            restorePreviewAfterCapture()
                        }
                        capturingNow.set(false)
                        activity.runOnUiThread {
                            try { channel.invokeMethod("onCaptureExposed", null) } catch (_: Exception) {}
                        }
                        val chars = activeStillChars ?: activeChars
                        if (chars != null) {
                            dispatchMultiFrameRawWriteAsync(
                                frames = listOf(Pair(zslFrame, zslRes)),
                                cb = cbWrapper,
                                chars = chars,
                                includeGps = includeGps,
                                hdrExtendStops = 0,
                                captureTimestampMs = shotTimestampMs,
                                previewNeutralOverride = frozenZslNeutral,
                                previewAwbGainsOverride = frozenZslAwbGains,
                                previewNeutralIsPhysicalOverride = frozenZslNeutralIsPhys,
                            )
                            return
                        }
                    }
                }

                lastZslCaptureHit = false
                lastZslCaptureAgeMs = -1L
                onDemandCaptureWaiting.set(true)
                synchronized(captureLock) {
                    pendingStillImage?.close()
                    pendingStillImage = null
                    pendingStillResult = null
                    pendingIncludeGps = includeGps
                    pendingCaptureTimestampMs = shotTimestampMs
                    pendingStillCallback = cbWrapper
                }

                val device = cameraDevice!!
                val session = captureSession!!
                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                req.addTarget(stillReader!!.surface)
                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                val captureOrient = computeCaptureOrientationDeg()
                req.set(CaptureRequest.JPEG_ORIENTATION, captureOrient)
                if (includeGps) {
                    cachedLocation?.let { loc ->
                        try { req.set(CaptureRequest.JPEG_GPS_LOCATION, loc) } catch (_: Exception) {}
                    }
                }
                applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
                if (activeSupportsRaw) {
                    try { req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.COLOR_CORRECTION_ABERRATION_MODE, CameraMetadata.COLOR_CORRECTION_ABERRATION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.HOT_PIXEL_MODE, CameraMetadata.HOT_PIXEL_MODE_FAST) } catch (_: Exception) {}
                }
                session.capture(req.build(), object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureCompleted(
                        session: CameraCaptureSession,
                        request: CaptureRequest,
                        captureResult: TotalCaptureResult,
                    ) {
                        synchronized(captureLock) {
                            pendingStillResult = captureResult
                            tryFinishStillCaptureLocked()
                        }
                        // Explicitly re-assert repeating preview + YUV sub-preview stream so HALs
                        // that pause repeating requests on RAW_SENSOR still capture never freeze sub-preview.
                        cameraHandler?.post {
                            restorePreviewAfterCapture()
                        }
                    }

                    override fun onCaptureFailed(
                        session: CameraCaptureSession,
                        request: CaptureRequest,
                        failure: android.hardware.camera2.CaptureFailure,
                    ) {
                        val cb = synchronized(captureLock) {
                            pendingStillImage?.close()
                            pendingStillImage = null
                            pendingStillResult = null
                            val c = pendingStillCallback
                            pendingStillCallback = null
                            c
                        }
                        onDemandCaptureWaiting.set(false)
                        capturingNow.set(false)
                        val hadFailFlash = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn
                        flashCaptureActive = false
                        flashTorchActive = false
                        if (hadFailFlash) {
                            setAuxTorchLocked(false, force = true)
                        }
                        cb?.invoke(null, "Capture failed: reason=${failure.reason}")
                        cameraHandler?.post { forceTurnOffFlashTorchLocked(stopRepeatingFirst = hadFailFlash) }
                    }

                    override fun onCaptureSequenceAborted(session: CameraCaptureSession, sequenceId: Int) {
                        val hadAbortFlash = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn
                        flashCaptureActive = false
                        flashTorchActive = false
                        if (hadAbortFlash) {
                            setAuxTorchLocked(false, force = true)
                        }
                        onDemandCaptureWaiting.set(false)
                        capturingNow.set(false)
                        cameraHandler?.post { forceTurnOffFlashTorchLocked(stopRepeatingFirst = hadAbortFlash) }
                    }
                }, handler)
                }

                if (flashPrepState != FlashPrepState.OFF) {
                    if (flashPrepState == FlashPrepState.PREPARING) {
                        flashPrepTimeoutRunnable?.let { handler.removeCallbacks(it) }
                        flashPrepTimeoutRunnable = null
                        flashMeasuredExposureNs = lastAeExposureNs.coerceAtLeast(1_000_000L)
                        flashMeasuredIso = lastAeIso.coerceAtLeast(50)
                        flashMeasuredPostRawBoost = lastAePostRawBoost.coerceIn(100, 1600)
                        flashMeasuredNeutral = lastPreviewNeutral?.takeIf { !isDegenerateUnitRgb(it) }?.clone()
                        flashMeasuredAwbGains = lastPreviewAwbGains?.takeIf { !isDegenerateUnitRgb(it) }?.clone()
                        flashPrepState = FlashPrepState.READY
                        notifyFlashState(FlashPrepState.READY)
                    }
                    flashCaptureSeq += 1L
                    activeFlashCaptureTag = "flash_cap_$flashCaptureSeq"
                    flashCaptureStartedMs = System.currentTimeMillis()
                    val capFlashSrc = resolveFlashSource(activeChars, activeOpenCameraId, activeLensId, activeLensFacing)
                    if (capFlashSrc == FlashSource.AUX_TORCH) {
                        if (!setAuxTorchLocked(true)) {
                            resetFlashStateLocked(notify = true)
                            executeCaptureBody()
                            return@post
                        }
                    }
                    flashCaptureNeutral = null
                    flashCaptureAwbGains = null
                    flashCaptureNeutralIsPhysical = false
                    flashCapturePrevNeutral = null
                    flashCaptureAwbStableFrames = 0
                    flashWarmupAwbExtraFrames = 4
                    flashCaptureActive = true
                    flashTorchActive = true
                    flashCaptureMinSensorTs = 0L
                    flashWarmupSkipLitFrames = when (capFlashSrc) {
                        FlashSource.AUX_TORCH -> 3
                        FlashSource.SCREEN -> 1
                        else -> 2
                    }
                    flashWarmupWaitFrames = if (capFlashSrc == FlashSource.SCREEN) 2 else 4
                    clearZslRing()
                    updateRepeatingPreview(triggerAf = false)
                    var fired = false
                    fun fireAfterWarmup(timedOut: Boolean) {
                        if (fired) return
                        fired = true
                        val warmupElapsedMs = System.currentTimeMillis() - flashCaptureStartedMs
                        val lastRes = lastPreviewCaptureResult
                        android.util.Log.i(
                            "PhotonFlash",
                            "Flash warmup done (timedOut=$timedOut, elapsedMs=$warmupElapsedMs, " +
                                "minTs=$flashCaptureMinSensorTs, " +
                                "flashMode=${lastRes?.get(CaptureResult.FLASH_MODE)}, " +
                                "flashState=${lastRes?.get(CaptureResult.FLASH_STATE)})",
                        )
                        flashWarmupSkipLitFrames = 0
                        flashWarmupWaitFrames = 0
                        flashWarmupCallback = null
                        flashWarmupTimeoutRunnable?.let { handler.removeCallbacks(it) }
                        flashWarmupTimeoutRunnable = null
                        try {
                            executeCaptureBody()
                        } catch (e: Exception) {
                            restorePreviewAfterCapture()
                            capturingNow.set(false)
                            cbWrapper(null, e.message ?: e.toString())
                        }
                    }
                    flashWarmupCallback = { fireAfterWarmup(false) }
                    val warmupTimeout = Runnable { fireAfterWarmup(true) }
                    flashWarmupTimeoutRunnable = warmupTimeout
                    handler.postDelayed(warmupTimeout, if (capFlashSrc == FlashSource.SCREEN) 500L else 950L)
                } else {
                    executeCaptureBody()
                }
            } catch (e: Exception) {
                val hadCatchFlash = flashCaptureActive || flashTorchActive || auxTorchActive || auxTorchReportedOn
                flashCaptureActive = false
                flashTorchActive = false
                if (hadCatchFlash) {
                    setAuxTorchLocked(false, force = true)
                    submitExplicitFlashOffFrame(stopRepeatingFirst = true)
                }
                onDemandCaptureWaiting.set(false)
                capturingNow.set(false)
                try { updateRepeatingPreview(triggerAf = false) } catch (_: Exception) {}
                activity.runOnUiThread {
                    result.error("CAPTURE_ERROR", e.message ?: e.toString(), null)
                }
            }
        }
    }

    private fun onStillImageAvailable(img: Image) {
        synchronized(captureLock) {
            pendingStillImage?.close()
            pendingStillImage = img
            tryFinishStillCaptureLocked()
        }
    }

    private fun tryFinishStillCaptureLocked() {
        val img = pendingStillImage ?: return
        val res = pendingStillResult ?: return
        val cb = pendingStillCallback ?: return
        val chars = activeStillChars ?: activeChars ?: return
        val includeGps = pendingIncludeGps
        val captureMs = pendingCaptureTimestampMs.takeIf { it > 0L } ?: System.currentTimeMillis()
        pendingStillImage = null
        pendingStillResult = null
        pendingStillCallback = null
        onDemandCaptureWaiting.set(false)
        // Release hardware capture guard before 20MB+ DNG disk encoding so sub-preview never freezes
        capturingNow.set(false)
        activity.runOnUiThread {
            try { channel.invokeMethod("onCaptureExposed", null) } catch (_: Exception) {}
        }
        dispatchStillWriteAsync(img, res, cb, chars, includeGps, captureMs)
    }

    private fun writeSingleZslRawDng(
        frame: ZslRawFrame,
        res: TotalCaptureResult,
        outFile: File,
        chars: CameraCharacteristics,
        physId: String?,
        orient: Int,
        includeGps: Boolean,
        previewSnap: SubPreviewFrame?,
        captureTimestampMs: Long = System.currentTimeMillis(),
        previewNeutralOverride: DoubleArray? = null,
        previewAwbGainsOverride: DoubleArray? = null,
        previewNeutralIsPhysicalOverride: Boolean? = null,
    ) {
        val rawPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            res.physicalCameraTotalResults[physId]
        } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            @Suppress("DEPRECATION")
            res.physicalCameraResults[physId]
        } else {
            null
        }
        val physNeutral = rawPhysRes?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
        val physNeutralValid = physNeutral != null && physNeutral.size == 3 &&
            physNeutral.all { it.denominator != 0 && it.toDouble() > 1e-4 && it.toDouble().isFinite() }
        val physHasCoreExif = rawPhysRes != null &&
            rawPhysRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) != null &&
            rawPhysRes.get(CaptureResult.SENSOR_SENSITIVITY) != null &&
            rawPhysRes.get(CaptureResult.LENS_FOCAL_LENGTH) != null &&
            rawPhysRes.get(CaptureResult.LENS_APERTURE) != null
        val dngResult: CaptureResult = if (rawPhysRes != null && physNeutralValid && physHasCoreExif) {
            rawPhysRes
        } else {
            res
        }
        val wbSourceResult: CaptureResult = if (rawPhysRes != null && physNeutralValid) rawPhysRes else res

        val dng = DngCreator(chars, dngResult)
        dng.setOrientation(sensorOrientToExif(orient))
        dng.setDescription("Photon Meteor RAW")
        if (includeGps) {
            getLastKnownLocationSafe()?.let { dng.setLocation(it) }
        }
        previewSnap?.let { snap ->
            try {
                buildDngThumbnailBitmap(snap)?.let { bmp ->
                    dng.setThumbnail(bmp)
                    bmp.recycle()
                }
            } catch (_: Exception) {}
        }
        FileOutputStream(outFile).use { fos ->
            dng.writeByteBuffer(fos, Size(frame.width, frame.height), ByteBuffer.wrap(frame.bytes).order(ByteOrder.nativeOrder()), 0L)
        }
        dng.close()
        try {
            ensureDngExifMetadataInPlace(
                dngFile = outFile,
                chars = chars,
                primaryResult = dngResult,
                fallbackResult = res,
                captureTimestampMs = captureTimestampMs,
            )
        } catch (_: Exception) {}
        try {
            val alignedNeutral = resolvePreviewAlignedAsShotNeutral(
                stillResult = wbSourceResult,
                previewNeutral = previewNeutralOverride ?: lastPreviewNeutral,
                previewGains = previewAwbGainsOverride ?: lastPreviewAwbGains,
                previewNeutralIsPhysical = previewNeutralIsPhysicalOverride ?: lastPreviewNeutralIsPhysical,
            )
            val wbR = activeWbGainR
            val wbB = activeWbGainB
            val hasUserWb = abs(wbR - 1.0) > 0.005 || abs(wbB - 1.0) > 0.005
            var finalNeutral = alignedNeutral ?: if (wbSourceResult !== dngResult) {
                extractValidNeutral(wbSourceResult)
            } else {
                null
            }
            if (hasUserWb) {
                val baseNeutral = finalNeutral ?: extractValidNeutral(wbSourceResult)
                if (baseNeutral != null) {
                    val adjR = baseNeutral[0] / wbR
                    val adjG = baseNeutral[1]
                    val adjB = baseNeutral[2] / wbB
                    val mx = max(adjR, max(adjG, adjB)).coerceAtLeast(1e-6)
                    finalNeutral = doubleArrayOf(adjR / mx, adjG / mx, adjB / mx)
                }
            }
            if (finalNeutral != null) {
                patchDngAsShotNeutralInPlace(outFile, finalNeutral)
            }
        } catch (_: Exception) {}
    }

    private fun resolvePhysicalCaptureResult(res: TotalCaptureResult, physId: String?): CaptureResult? {
        if (physId == null) return null
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            res.physicalCameraTotalResults[physId]
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            @Suppress("DEPRECATION")
            res.physicalCameraResults[physId]
        } else null
    }

    private fun writePmRawBurstSidecar(
        frame: ZslRawFrame,
        res: TotalCaptureResult,
        outFile: File,
        chars: CameraCharacteristics,
        exposureProduct: Float,
        physId: String? = null,
    ) {
        val cfaArr = when (chars.get(CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT)) {
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GRBG -> byteArrayOf(1, 0, 2, 1)
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GBRG -> byteArrayOf(1, 2, 0, 1)
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_BGGR -> byteArrayOf(2, 1, 1, 0)
            else -> byteArrayOf(0, 1, 1, 2)
        }
        val blackFloats = FloatArray(4)
        val rawPhysRes = resolvePhysicalCaptureResult(res, physId)
        val dynBlack = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            rawPhysRes?.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
                ?: res.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
        } else null
        if (dynBlack != null && dynBlack.size >= 4) {
            for (i in 0 until 4) blackFloats[i] = dynBlack[i]
        } else {
            val pat = chars.get(CameraCharacteristics.SENSOR_BLACK_LEVEL_PATTERN)
            if (pat != null) {
                val ints = IntArray(4)
                pat.copyTo(ints, 0)
                for (i in 0 until 4) blackFloats[i] = ints[i].toFloat()
            }
        }
        val whiteLevel = (chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL) ?: 65535).toFloat()

        val hdrBuf = ByteBuffer.allocate(64).order(ByteOrder.LITTLE_ENDIAN)
        hdrBuf.put('P'.code.toByte())
        hdrBuf.put('M'.code.toByte())
        hdrBuf.put('R'.code.toByte())
        hdrBuf.put('W'.code.toByte())
        hdrBuf.putInt(1)
        hdrBuf.putInt(frame.width)
        hdrBuf.putInt(frame.height)
        hdrBuf.put(cfaArr)
        for (i in 0 until 4) hdrBuf.putFloat(blackFloats[i])
        for (i in 0 until 4) hdrBuf.putFloat(whiteLevel)
        hdrBuf.putFloat(exposureProduct)
        hdrBuf.putLong(0L)

        java.io.BufferedOutputStream(FileOutputStream(outFile), 256 * 1024).use { bos ->
            bos.write(hdrBuf.array())
            bos.write(frame.bytes)
        }
    }

    private fun dispatchMultiFrameRawWriteAsync(
        frames: List<Pair<ZslRawFrame, TotalCaptureResult>>,
        cb: (Map<String, Any?>?, String?) -> Unit,
        chars: CameraCharacteristics,
        includeGps: Boolean,
        hdrExtendStops: Int,
        captureTimestampMs: Long = System.currentTimeMillis(),
        previewNeutralOverride: DoubleArray? = null,
        previewAwbGainsOverride: DoubleArray? = null,
        previewNeutralIsPhysicalOverride: Boolean? = null,
    ) {
        val physId = activePhysicalCameraId
        val devRot = deviceRotationDeg
        val orient = computeCaptureOrientationDeg(devRot)
        val capturedAvgLinY = lastPreviewAvgLinY
        val previewSnap = lastPreviewSnapshot.get()
        val capturedPreviewNeutral = (previewNeutralOverride ?: lastPreviewNeutral)?.clone()
        val capturedPreviewAwbGains = (previewAwbGainsOverride ?: lastPreviewAwbGains)?.clone()
        val capturedPreviewNeutralIsPhys = previewNeutralIsPhysicalOverride ?: lastPreviewNeutralIsPhysical
        val hasMultiFrame = frames.size > 1

        ioExecutor.execute {
            try {
                val writeStartNs = System.nanoTime()
                val stamp = SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date(captureTimestampMs))
                val fileName = "PM_$stamp.pmdng"
                val cacheDir = File(activity.cacheDir, "camera_captures").apply { mkdirs() }
                val localFile = File(cacheDir, fileName)

                val (baseFrame, baseRes) = frames[0]
                val baseWidth = baseFrame.width
                val baseHeight = baseFrame.height
                writeSingleZslRawDng(
                    frame = baseFrame,
                    res = baseRes,
                    outFile = localFile,
                    chars = chars,
                    physId = physId,
                    orient = orient,
                    includeGps = includeGps,
                    previewSnap = previewSnap,
                    captureTimestampMs = captureTimestampMs,
                    previewNeutralOverride = capturedPreviewNeutral,
                    previewAwbGainsOverride = capturedPreviewAwbGains,
                    previewNeutralIsPhysicalOverride = capturedPreviewNeutralIsPhys,
                )
                baseFrame.release()

                fun extractExpProd(r: TotalCaptureResult): Double {
                    val physR = resolvePhysicalCaptureResult(r, physId)
                    val expNs = (physR?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        ?: r.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        ?: 10_000_000L).coerceAtLeast(1_000L)
                    val iso = (physR?.get(CaptureResult.SENSOR_SENSITIVITY)
                        ?: r.get(CaptureResult.SENSOR_SENSITIVITY)
                        ?: 100).coerceAtLeast(10)
                    val boost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        (physR?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                            ?: r.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                            ?: 100).coerceIn(100, 1600)
                    } else 100
                    return (expNs.toDouble() / 1_000_000_000.0) * iso.toDouble() * (boost.toDouble() / 100.0)
                }
                fun extractDynWl(r: TotalCaptureResult): Int? {
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return null
                    val physR = resolvePhysicalCaptureResult(r, physId)
                    return try {
                        (physR?.get(CaptureResult.SENSOR_DYNAMIC_WHITE_LEVEL)
                            ?: r.get(CaptureResult.SENSOR_DYNAMIC_WHITE_LEVEL))
                            ?.takeIf { it in 256..65535 }
                    } catch (_: Exception) { null }
                }
                fun extractNoiseProfile(r: TotalCaptureResult): List<List<Double>>? {
                    val physR = resolvePhysicalCaptureResult(r, physId)
                    val np = try {
                        physR?.get(CaptureResult.SENSOR_NOISE_PROFILE)
                            ?: r.get(CaptureResult.SENSOR_NOISE_PROFILE)
                    } catch (_: Exception) { null }
                    if (np == null || np.isEmpty()) return null
                    return np.map { listOf(it.first.coerceAtLeast(0.0), it.second.coerceAtLeast(0.0)) }
                }
                fun extractMeanOisShiftMm(r: TotalCaptureResult): Pair<Double, Double>? {
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return null
                    val physR = resolvePhysicalCaptureResult(r, physId)
                    val samples = try {
                        physR?.get(CaptureResult.STATISTICS_OIS_SAMPLES)
                            ?: r.get(CaptureResult.STATISTICS_OIS_SAMPLES)
                    } catch (_: Exception) { null }
                    if (samples == null || samples.isEmpty()) return null
                    var sx = 0.0; var sy = 0.0
                    for (s in samples) { sx += s.xshift.toDouble(); sy += s.yshift.toDouble() }
                    return Pair(sx / samples.size, sy / samples.size)
                }
                fun extractSkewNs(r: TotalCaptureResult): Long? {
                    val physR = resolvePhysicalCaptureResult(r, physId)
                    return try {
                        (physR?.get(CaptureResult.SENSOR_ROLLING_SHUTTER_SKEW)
                            ?: r.get(CaptureResult.SENSOR_ROLLING_SHUTTER_SKEW))
                            ?.takeIf { it > 0L }
                    } catch (_: Exception) { null }
                }
                val physSizeMm = chars.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                val pxPerMmX = if (physSizeMm != null && physSizeMm.width > 0.1f && baseWidth > 0) baseWidth / physSizeMm.width.toDouble() else null
                val pxPerMmY = if (physSizeMm != null && physSizeMm.height > 0.1f && baseHeight > 0) baseHeight / physSizeMm.height.toDouble() else null
                val baseOisMm = extractMeanOisShiftMm(baseRes)
                fun computeRelOisPx(r: TotalCaptureResult): List<Double>? {
                    val b = baseOisMm ?: return null
                    val cur = extractMeanOisShiftMm(r) ?: return null
                    val kx = pxPerMmX ?: return null
                    val ky = pxPerMmY ?: return null
                    val dx = (cur.first - b.first) * kx
                    val dy = (cur.second - b.second) * ky
                    return if (dx.isFinite() && dy.isFinite() && kotlin.math.abs(dx) <= 64.0 && kotlin.math.abs(dy) <= 64.0) listOf(dx, dy) else null
                }

                val hdrPaths = mutableListOf(localFile.absolutePath)
                val hdrExpProducts = mutableListOf(extractExpProd(baseRes))
                val hdrDynWhiteLevels = mutableListOf<Int?>(extractDynWl(baseRes))
                val hdrNoiseProfiles = mutableListOf<List<List<Double>>?>(extractNoiseProfile(baseRes))
                val hdrOisShiftsPx = mutableListOf<List<Double>?>(if (baseOisMm != null && pxPerMmX != null) listOf(0.0, 0.0) else null)
                val hdrRollingSkewNs = mutableListOf<Long?>(extractSkewNs(baseRes))
                if (frames.size > 1) {
                    for (i in 1 until frames.size) {
                        val (extraFrame, extraRes) = frames[i]
                        val extraProd = extractExpProd(extraRes)
                        val extraFile = File(cacheDir, "PM_${stamp}_hdr$i.pmraw")
                        try {
                            writePmRawBurstSidecar(
                                frame = extraFrame,
                                res = extraRes,
                                outFile = extraFile,
                                chars = chars,
                                exposureProduct = extraProd.toFloat(),
                                physId = physId,
                            )
                            if (extraFile.exists() && extraFile.length() > 64) {
                                hdrPaths.add(extraFile.absolutePath)
                                hdrExpProducts.add(extraProd)
                                hdrDynWhiteLevels.add(extractDynWl(extraRes))
                                hdrNoiseProfiles.add(extractNoiseProfile(extraRes))
                                hdrOisShiftsPx.add(computeRelOisPx(extraRes))
                                hdrRollingSkewNs.add(extractSkewNs(extraRes))
                            }
                        } catch (_: Throwable) {
                            try { extraFile.delete() } catch (_: Throwable) {}
                        } finally {
                            try { extraFrame.release() } catch (_: Throwable) {}
                        }
                    }
                }
                val burstWriteMs = ((System.nanoTime() - writeStartNs) / 1_000_000L).coerceAtLeast(0L)
                if (hdrPaths.size > 1) {
                    android.util.Log.i("PhotonHDR", "Wrote ${hdrPaths.size} HDR frames (pmraw sidecars, ${burstWriteMs}ms, stops=$hdrExtendStops, evProds=$hdrExpProducts)")
                }

                // Round 113: Single-Frame-First MediaStore commit. Always write the intact
                // single-frame base DNG to MediaStore immediately (IS_PENDING=0) instead of
                // reserving a 0-byte IS_PENDING=1 placeholder. If the app is killed, OOMs, or
                // multi-frame merge fails later, the gallery already holds a 100% valid single RAW.
                val mediaUri = try {
                    saveRawCaptureToDocumentsPmCamera(localFile, fileName, captureTimestampMs)
                } catch (e: Exception) {
                    android.util.Log.e("PhotonCameraController", "MediaStore save failed for $fileName: ${e.message}")
                    ""
                }

                cb.invoke(
                    mapOf(
                        "uri" to mediaUri,
                        "readablePath" to localFile.absolutePath,
                        "displayName" to fileName,
                        "isRaw" to true,
                        "width" to baseWidth,
                        "height" to baseHeight,
                        "deviceOrientation" to devRot,
                        "previewAvgLinY" to capturedAvgLinY,
                        "previewRgba" to previewSnap?.rgba,
                        "previewFrameWidth" to (previewSnap?.width ?: 0),
                        "previewFrameHeight" to (previewSnap?.height ?: 0),
                        "hdrFramePaths" to if (hasMultiFrame && hdrPaths.size > 1) hdrPaths else emptyList<String>(),
                        "hdrFrameExposureProducts" to if (hasMultiFrame && hdrPaths.size > 1) hdrExpProducts else emptyList<Double>(),
                        "hdrDynamicWhiteLevels" to if (hasMultiFrame && hdrPaths.size > 1) hdrDynWhiteLevels else emptyList<Int?>(),
                        "hdrNoiseProfiles" to if (hasMultiFrame && hdrPaths.size > 1) hdrNoiseProfiles else emptyList<List<List<Double>>?>(),
                        "hdrOisShiftsPx" to if (hasMultiFrame && hdrPaths.size > 1) hdrOisShiftsPx else emptyList<List<Double>?>(),
                        "hdrRollingShutterSkewNs" to if (hasMultiFrame && hdrPaths.size > 1) hdrRollingSkewNs else emptyList<Long?>(),
                        "hdrExtendStops" to hdrExtendStops,
                        "burstWriteMs" to burstWriteMs,
                        "capturedAtMs" to captureTimestampMs,
                    ),
                    null,
                )
            } catch (t: Throwable) {
                android.util.Log.e("PhotonHDR", "dispatchMultiFrameRawWriteAsync failed: ${t.javaClass.simpleName}: ${t.message}")
                cb.invoke(null, t.message ?: t.toString())
            } finally {
                for ((f, _) in frames) {
                    try { f.release() } catch (_: Throwable) {}
                }
            }
        }
    }

    /**
     * Round 149: Persists a non-RAW multi-frame JPEG HDR burst (4x 0EV + 1x +EV + 1..3x -EV)
     * to local cache, immediately commits the intact 0EV JPEG to Pictures/PMCamera as a
     * crash-safe fallback, and returns `isJpegHdrToRaw = true` for background Rust PMDNG synthesis.
     */
    private fun dispatchMultiFrameJpegWriteAsync(
        frames: List<Triple<CapturedJpegFrame, TotalCaptureResult?, Double>>,
        cb: (Map<String, Any?>?, String?) -> Unit,
        chars: CameraCharacteristics,
        hdrExtendStops: Int,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ) {
        val devRot = deviceRotationDeg
        val orient = computeCaptureOrientationDeg(devRot)
        val previewSnap = lastPreviewSnapshot.get()
        val capturedAvgLinY = lastPreviewAvgLinY
        ioExecutor.execute {
            try {
                val writeStartNs = System.nanoTime()
                val basePair = frames.first()
                val baseFrame = basePair.first
                val stamp = SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date(captureTimestampMs))
                val fileName = "PM_$stamp.jpg"
                val cacheDir = File(activity.cacheDir, "camera_captures").apply { mkdirs() }
                val localFile = File(cacheDir, fileName)

                FileOutputStream(localFile).use { fos ->
                    fos.write(baseFrame.bytes)
                }
                try {
                    val jExif = ExifInterface(localFile.absolutePath)
                    val curOri = jExif.getAttributeInt(
                        ExifInterface.TAG_ORIENTATION,
                        ExifInterface.ORIENTATION_UNDEFINED,
                    )
                    if (curOri == ExifInterface.ORIENTATION_UNDEFINED) {
                        jExif.setAttribute(
                            ExifInterface.TAG_ORIENTATION,
                            sensorOrientToExif(orient).toString(),
                        )
                    }
                    val localDtStr = SimpleDateFormat("yyyy:MM:dd HH:mm:ss", Locale.US).format(Date(captureTimestampMs))
                    val tzOffMin = java.util.TimeZone.getDefault().getOffset(captureTimestampMs) / 60000
                    val tzSign = if (tzOffMin >= 0) "+" else "-"
                    val tzAbs = abs(tzOffMin)
                    val tzOffsetStr = String.format(Locale.US, "%s%02d:%02d", tzSign, tzAbs / 60, tzAbs % 60)
                    jExif.setAttribute(ExifInterface.TAG_DATETIME, localDtStr)
                    jExif.setAttribute(ExifInterface.TAG_DATETIME_ORIGINAL, localDtStr)
                    jExif.setAttribute(ExifInterface.TAG_DATETIME_DIGITIZED, localDtStr)
                    jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME, tzOffsetStr)
                    jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME_ORIGINAL, tzOffsetStr)
                    jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME_DIGITIZED, tzOffsetStr)
                    jExif.saveAttributes()
                } catch (_: Exception) {}

                fun resolveExposureProduct(res: TotalCaptureResult?, planned: Double): Double {
                    val expNs = res?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                    val iso = res?.get(CaptureResult.SENSOR_SENSITIVITY)
                    if (expNs != null && expNs > 0L && iso != null && iso > 0) {
                        return (expNs.toDouble() / 1_000_000_000.0) * iso.toDouble()
                    }
                    return if (planned.isFinite() && planned > 0.0) planned else 1.0
                }

                val hdrPaths = mutableListOf<String>()
                val hdrExpProducts = mutableListOf<Double>()
                hdrPaths.add(localFile.absolutePath)
                hdrExpProducts.add(resolveExposureProduct(basePair.second, basePair.third))

                for (i in 1 until frames.size) {
                    val (jf, resI, plannedI) = frames[i]
                    val extraFile = File(cacheDir, "PM_${stamp}_hdr$i.jpg")
                    try {
                        FileOutputStream(extraFile).use { fos ->
                            fos.write(jf.bytes)
                        }
                        hdrPaths.add(extraFile.absolutePath)
                        hdrExpProducts.add(resolveExposureProduct(resI, plannedI))
                    } catch (e: Exception) {
                        android.util.Log.w("PhotonHDR", "Skip JPEG HDR frame $i: ${e.message}")
                    }
                }

                val burstWriteMs = ((System.nanoTime() - writeStartNs) / 1_000_000L).coerceAtLeast(0L)
                android.util.Log.i(
                    "PhotonHDR",
                    "Wrote ${hdrPaths.size} JPEG HDR frames (${burstWriteMs}ms, stops=$hdrExtendStops, evProds=$hdrExpProducts)",
                )

                // Only commit JPEG immediately when single-frame (hdrPaths.size <= 1).
                // For multi-frame JPEG HDR -> PMDNG, defer JPEG commit so no orphan .jpg is left
                // in Pictures/PMCamera when PMDNG synthesis succeeds (only commit via
                // commitFallbackJpegToMediaStore if PMDNG synthesis fails).
                val mediaUri = if (hdrPaths.size <= 1) {
                    try {
                        saveCaptureToPicturesPhotonMeteor(localFile, fileName, "image/jpeg", orient, captureTimestampMs)
                    } catch (e: Exception) {
                        android.util.Log.e("PhotonCameraController", "JPEG fallback save failed for $fileName: ${e.message}")
                        ""
                    }
                } else {
                    ""
                }

                cb.invoke(
                    mapOf(
                        "uri" to mediaUri,
                        "readablePath" to localFile.absolutePath,
                        "displayName" to fileName,
                        "isRaw" to false,
                        "isJpegHdrToRaw" to (hdrPaths.size > 1),
                        "width" to baseFrame.width,
                        "height" to baseFrame.height,
                        "deviceOrientation" to devRot,
                        "previewAvgLinY" to capturedAvgLinY,
                        "previewRgba" to previewSnap?.rgba,
                        "previewFrameWidth" to (previewSnap?.width ?: 0),
                        "previewFrameHeight" to (previewSnap?.height ?: 0),
                        "hdrFramePaths" to if (hdrPaths.size > 1) hdrPaths else emptyList<String>(),
                        "hdrFrameExposureProducts" to if (hdrPaths.size > 1) hdrExpProducts else emptyList<Double>(),
                        "hdrExtendStops" to hdrExtendStops,
                        "burstWriteMs" to burstWriteMs,
                        "capturedAtMs" to captureTimestampMs,
                    ),
                    null,
                )
            } catch (t: Throwable) {
                android.util.Log.e("PhotonHDR", "dispatchMultiFrameJpegWriteAsync failed: ${t.javaClass.simpleName}: ${t.message}")
                cb.invoke(null, t.message ?: t.toString())
            }
        }
    }

    fun probeHdrBurstCapture(hdrExtendStops: Int, result: MethodChannel.Result) {
        val handler = cameraHandler
        if (handler == null || cameraDevice == null || captureSession == null || stillReader == null) {
            activity.runOnUiThread {
                result.success(mapOf("ok" to false, "error" to "Camera not open"))
            }
            return
        }
        if (!activeSupportsRaw) {
            handler.post {
                val chars = activeStillChars ?: activeChars
                val device = cameraDevice
                val session = captureSession
                val reader = stillReader
                val captureOrient = computeCaptureOrientationDeg()
                if (chars == null || device == null || session == null || reader == null) {
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "activeSupportsRaw" to false, "error" to "Camera state unavailable"))
                    }
                    return@post
                }
                try {
                    val clampedStops = hdrExtendStops.coerceIn(1, 10)
                    val plusStops = min(clampedStops, 4)
                    val underCount = ((clampedStops + 3) / 4).coerceAtLeast(1)
                    val underStopsList = (1..underCount)
                        .map { k -> ((clampedStops * k + underCount / 2) / underCount).coerceIn(1, clampedStops) }
                        .distinct()
                    val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                    val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                    val hwLevel = chars.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)
                        ?: CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY
                    val canUseManualExp = expRange != null &&
                        isoRange != null &&
                        hwLevel != CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY
                    val jpegHdrMode = if (canUseManualExp) "manual" else "ae_comp"

                    val burstReqs = mutableListOf<CaptureRequest>()
                    val plannedExpProducts = mutableListOf<Double>()
                    var totalBurstExpMs = 0L
                    var baseExpNs = lastPreviewCaptureResult?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        ?: lastAeExposureNs.coerceAtLeast(1_000_000L)
                    var baseIso = lastPreviewCaptureResult?.get(CaptureResult.SENSOR_SENSITIVITY)
                        ?: lastAeIso.coerceAtLeast(50)
                    var underReqExpNs = baseExpNs
                    var underReqIso = baseIso
                    var overReqExpNs = baseExpNs
                    var overReqIso = baseIso
                    val baseProd = if (canUseManualExp) {
                        (baseExpNs.toDouble() / 1_000_000_000.0) * baseIso.toDouble()
                    } else 1.0

                    fun applyGentleJpegIsp(req: CaptureRequest.Builder) {
                        try { req.set(CaptureRequest.CONTROL_AWB_LOCK, true) } catch (_: Exception) {}
                        try { req.set(CaptureRequest.CONTROL_SCENE_MODE, CameraMetadata.CONTROL_SCENE_MODE_DISABLED) } catch (_: Exception) {}
                        try { req.set(CaptureRequest.CONTROL_EFFECT_MODE, CameraMetadata.CONTROL_EFFECT_MODE_OFF) } catch (_: Exception) {}
                        try {
                            val availEdge = chars.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES)
                            when {
                                availEdge?.contains(CameraMetadata.EDGE_MODE_OFF) == true ->
                                    req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF)
                                availEdge?.contains(CameraMetadata.EDGE_MODE_FAST) == true ->
                                    req.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_FAST)
                            }
                        } catch (_: Exception) {}
                        try {
                            val availNr = chars.get(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES)
                            when {
                                availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_FAST) == true ->
                                    req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_FAST)
                                availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL) == true ->
                                    req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL)
                                availNr?.contains(CameraMetadata.NOISE_REDUCTION_MODE_OFF) == true ->
                                    req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF)
                            }
                        } catch (_: Exception) {}
                        try { req.set(CaptureRequest.JPEG_QUALITY, 95.toByte()) } catch (_: Exception) {}
                        req.set(CaptureRequest.JPEG_ORIENTATION, captureOrient)
                    }

                    if (canUseManualExp) {
                        val (ovExp, ovIso, _) = computeBracketExposureSpec(baseExpNs, baseIso, plusStops, chars, 100, null)
                        overReqExpNs = ovExp
                        overReqIso = ovIso
                        val underSpecs = underStopsList.map { uStops ->
                            computeBracketExposureSpec(baseExpNs, baseIso, -uStops, chars, 100, null)
                        }
                        underSpecs.lastOrNull()?.let {
                            underReqExpNs = it.first
                            underReqIso = it.second
                        }
                        fun buildProbeJpegManualReq(expNs: Long, iso: Int): CaptureRequest {
                            val req = try {
                                device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                            } catch (_: Exception) {
                                device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                            }
                            req.addTarget(reader.surface)
                            applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                            applyCamera2OpticalAndStatsRequests(req, chars, false)
                            req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
                            req.set(CaptureRequest.SENSOR_EXPOSURE_TIME, expNs)
                            req.set(CaptureRequest.SENSOR_SENSITIVITY, iso)
                            if (expNs > 33_333_333L) {
                                try { req.set(CaptureRequest.SENSOR_FRAME_DURATION, expNs) } catch (_: Exception) {}
                            }
                            applyGentleJpegIsp(req)
                            req.setTag((expNs.toDouble() / 1_000_000_000.0) * iso.toDouble())
                            return req.build()
                        }
                        for (i in 0 until 2) {
                            burstReqs.add(buildProbeJpegManualReq(baseExpNs, baseIso))
                            plannedExpProducts.add(baseProd)
                            totalBurstExpMs += baseExpNs / 1_000_000L
                        }
                        burstReqs.add(buildProbeJpegManualReq(ovExp, ovIso))
                        plannedExpProducts.add((ovExp.toDouble() / 1_000_000_000.0) * ovIso.toDouble())
                        totalBurstExpMs += ovExp / 1_000_000L
                        for ((uExp, uIso, _) in underSpecs) {
                            burstReqs.add(buildProbeJpegManualReq(uExp, uIso))
                            plannedExpProducts.add((uExp.toDouble() / 1_000_000_000.0) * uIso.toDouble())
                            totalBurstExpMs += uExp / 1_000_000L
                        }
                    } else {
                        val aeRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
                        val aeStepRat = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)
                        val evStep = aeStepRat?.toDouble()?.takeIf { it > 1e-4 } ?: (1.0 / 3.0)
                        val minComp = aeRange?.lower ?: -12
                        val maxComp = aeRange?.upper ?: 12
                        val baseComp = resolveEffectiveEvSteps().coerceIn(minComp, maxComp)
                        fun buildProbeJpegAeReq(compSteps: Int): CaptureRequest {
                            val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                            req.addTarget(reader.surface)
                            applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                            applyCamera2OpticalAndStatsRequests(req, chars, false)
                            req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
                            try { req.set(CaptureRequest.CONTROL_AE_LOCK, false) } catch (_: Exception) {}
                            req.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, compSteps)
                            applyGentleJpegIsp(req)
                            req.setTag(Math.pow(2.0, (compSteps - baseComp) * evStep))
                            return req.build()
                        }
                        for (i in 0 until 2) {
                            burstReqs.add(buildProbeJpegAeReq(baseComp))
                            plannedExpProducts.add(1.0)
                        }
                        val plusComp = (baseComp + (plusStops / evStep).roundToInt()).coerceIn(minComp, maxComp)
                        burstReqs.add(buildProbeJpegAeReq(plusComp))
                        plannedExpProducts.add(Math.pow(2.0, (plusComp - baseComp) * evStep))
                        for (uStops in underStopsList) {
                            val minusComp = (baseComp - (uStops / evStep).roundToInt()).coerceIn(minComp, maxComp)
                            burstReqs.add(buildProbeJpegAeReq(minusComp))
                            plannedExpProducts.add(Math.pow(2.0, (minusComp - baseComp) * evStep))
                        }
                        totalBurstExpMs = burstReqs.size * 120L
                    }

                    val probeDone = AtomicBoolean(false)
                    fun finishJpegProbe(timedOut: Boolean) {
                        if (!probeDone.compareAndSet(false, true)) return
                        hdrBurstWaiting.set(false)
                        hdrBurstTimeoutRunnable?.let { handler.removeCallbacks(it) }
                        hdrBurstTimeoutRunnable = null
                        cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }

                        val collected = synchronized(hdrBurstLock) {
                            val orderedTs = hdrBurstTargetTimestamps.sorted()
                            val jpegsByTs = hdrBurstJpegByTs.toMap()
                            val earlyJpegs = hdrBurstEarlyJpegs.toList()
                            val resByTs = hdrBurstResultsByTs.toMap()
                            val plannedByTs = hdrBurstPlannedExpByTs.toMap()
                            val plannedList = hdrBurstPlannedExpList
                            val bExpect = hdrBurstExpected
                            hdrBurstIsJpeg = false
                            hdrBurstBaseFrames = mutableListOf()
                            hdrBurstTargetTimestamps = mutableSetOf()
                            hdrBurstImagesByTs = mutableMapOf()
                            hdrBurstJpegByTs = mutableMapOf()
                            hdrBurstEarlyImages.clear()
                            hdrBurstEarlyJpegs.clear()
                            hdrBurstResultsByTs = mutableMapOf()
                            hdrBurstPlannedExpByTs = mutableMapOf()
                            hdrBurstPlannedExpList = emptyList()
                            hdrBurstCallback = null
                            hdrBurstCustomFinishHook = null

                            val out = mutableListOf<Triple<CapturedJpegFrame, TotalCaptureResult?, Double>>()
                            for ((idx, ts) in orderedTs.withIndex()) {
                                val jf = jpegsByTs[ts]
                                if (jf != null) {
                                    val planned = plannedByTs[ts] ?: plannedList.getOrNull(idx) ?: 1.0
                                    out.add(Triple(jf, resByTs[ts], planned))
                                }
                            }
                            if (out.isEmpty() && earlyJpegs.isNotEmpty()) {
                                val orderedRes = orderedTs.mapNotNull { resByTs[it] }
                                for ((idx, jf) in earlyJpegs.withIndex()) {
                                    val planned = plannedList.getOrNull(idx) ?: 1.0
                                    out.add(Triple(jf, orderedRes.getOrNull(idx), planned))
                                }
                            }
                            Pair(out, bExpect)
                        }
                        val frames = collected.first
                        val burstExpected = collected.second
                        val burstMatched = frames.size

                        ioExecutor.execute {
                            try {
                                val writeStartNs = System.nanoTime()
                                val stamp = SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date())
                                val cacheDir = File(activity.cacheDir, "camera_captures").apply { mkdirs() }
                                val paths = mutableListOf<String>()
                                val expProds = mutableListOf<Double>()
                                val details = mutableListOf<Map<String, Any?>>()
                                val hwMaxExpNs = expRange?.upper ?: 0L
                                val hwMaxIso = isoRange?.upper ?: 0

                                for ((idx, entry) in frames.withIndex()) {
                                    val (jf, tr, planned) = entry
                                    val expNs = tr?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                                    val iso = tr?.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
                                    val prod = if (expNs > 0L && iso > 0) {
                                        (expNs.toDouble() / 1_000_000_000.0) * iso.toDouble()
                                    } else {
                                        if (planned.isFinite() && planned > 0.0) planned else 1.0
                                    }
                                    val refBaseProd = expProds.firstOrNull()?.takeIf { it > 1e-9 } ?: baseProd.coerceAtLeast(1e-9)
                                    val evFromBase = if (prod > 1e-9) log2(prod / refBaseProd) else 0.0
                                    val fOut = File(cacheDir, "pm_jpeg_hdr_probe_${stamp}_$idx.jpg")
                                    FileOutputStream(fOut).use { fos -> fos.write(jf.bytes) }
                                    if (fOut.exists() && fOut.length() > 64) {
                                        paths.add(fOut.absolutePath)
                                        expProds.add(prod)
                                    }
                                    details.add(
                                        mapOf(
                                            "index" to idx,
                                            "source" to "jpeg_burst",
                                            "expNs" to expNs,
                                            "iso" to iso,
                                            "postRawBoost" to 100,
                                            "expProd" to prod,
                                            "evFromBase" to evFromBase,
                                            "fileBytes" to fOut.length(),
                                            "width" to jf.width,
                                            "height" to jf.height,
                                        ),
                                    )
                                }
                                val burstWriteMs = ((System.nanoTime() - writeStartNs) / 1_000_000L).coerceAtLeast(0L)
                                activity.runOnUiThread {
                                    result.success(
                                        mapOf(
                                            "ok" to (paths.size >= 2),
                                            "activeSupportsRaw" to false,
                                            "jpegHdrMode" to jpegHdrMode,
                                            "zslBaseCount" to 0,
                                            "burstExpected" to burstExpected,
                                            "burstMatched" to burstMatched,
                                            "timedOut" to timedOut,
                                            "antibandingMode" to antibandingMode,
                                            "baseExpNs" to baseExpNs,
                                            "baseIso" to baseIso,
                                            "baseBoost" to 100,
                                            "underReqExpNs" to underReqExpNs,
                                            "underReqIso" to underReqIso,
                                            "overReqExpNs" to overReqExpNs,
                                            "overReqIso" to overReqIso,
                                            "hwMaxExpNs" to hwMaxExpNs,
                                            "hwMaxIso" to hwMaxIso,
                                            "hwMaxBoost" to 100,
                                            "overHitHwCeiling" to false,
                                            "overHalClamped" to false,
                                            "burstWriteMs" to burstWriteMs,
                                            "sidecarFormat" to "jpg",
                                            "framePaths" to paths,
                                            "exposureProducts" to expProds,
                                            "frameDetails" to details,
                                        ),
                                    )
                                }
                            } catch (e: Exception) {
                                activity.runOnUiThread {
                                    result.success(mapOf("ok" to false, "activeSupportsRaw" to false, "error" to (e.message ?: e.toString())))
                                }
                            }
                        }
                    }

                    synchronized(hdrBurstLock) {
                        hdrBurstIsJpeg = true
                        hdrBurstBaseFrames = mutableListOf()
                        hdrBurstTargetTimestamps = mutableSetOf()
                        hdrBurstImagesByTs = mutableMapOf()
                        hdrBurstJpegByTs = mutableMapOf()
                        hdrBurstEarlyImages.clear()
                        hdrBurstEarlyJpegs.clear()
                        hdrBurstResultsByTs = mutableMapOf()
                        hdrBurstPlannedExpByTs = mutableMapOf()
                        hdrBurstPlannedExpList = plannedExpProducts.toList()
                        hdrBurstExpected = burstReqs.size
                        hdrBurstIncludeGps = false
                        hdrBurstExtendStops = clampedStops
                        hdrBurstCallback = null
                        hdrBurstCustomFinishHook = { timedOut -> finishJpegProbe(timedOut) }
                        hdrBurstWaiting.set(true)
                    }

                    val probeTimeout = Runnable { finishJpegProbe(true) }
                    hdrBurstTimeoutRunnable = probeTimeout
                    handler.postDelayed(probeTimeout, max(4500L, totalBurstExpMs * 2L + 3000L))

                    session.captureBurst(burstReqs, object : CameraCaptureSession.CaptureCallback() {
                        override fun onCaptureStarted(s: CameraCaptureSession, r: CaptureRequest, timestamp: Long, frameNumber: Long) {
                            synchronized(hdrBurstLock) {
                                if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                    hdrBurstTargetTimestamps.add(timestamp)
                                    (r.tag as? Double)?.let { hdrBurstPlannedExpByTs[timestamp] = it }
                                    matchEarlyImagesForTimestampLocked(timestamp)
                                    tryFinishHdrBurstLocked()
                                }
                            }
                        }
                        override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, cr: TotalCaptureResult) {
                            synchronized(hdrBurstLock) {
                                if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                    val ts = cr.get(CaptureResult.SENSOR_TIMESTAMP) ?: hdrBurstTargetTimestamps.lastOrNull()
                                    if (ts != null) {
                                        hdrBurstTargetTimestamps.add(ts)
                                        hdrBurstResultsByTs[ts] = cr
                                        (r.tag as? Double)?.let { hdrBurstPlannedExpByTs.putIfAbsent(ts, it) }
                                        matchEarlyImagesForTimestampLocked(ts)
                                    }
                                    tryFinishHdrBurstLocked()
                                }
                            }
                        }
                        override fun onCaptureFailed(s: CameraCaptureSession, r: CaptureRequest, failure: android.hardware.camera2.CaptureFailure) {
                            synchronized(hdrBurstLock) {
                                if (hdrBurstWaiting.get() && hdrBurstIsJpeg) {
                                    hdrBurstExpected = (hdrBurstExpected - 1).coerceAtLeast(0)
                                    tryFinishHdrBurstLocked()
                                }
                            }
                        }
                    }, handler)
                } catch (e: Exception) {
                    hdrBurstIsJpeg = false
                    hdrBurstCustomFinishHook = null
                    hdrBurstWaiting.set(false)
                    cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "activeSupportsRaw" to false, "error" to (e.message ?: e.toString())))
                    }
                }
            }
            return
        }
        handler.post {
            val chars = activeStillChars ?: activeChars
            val device = cameraDevice
            val session = captureSession
            val physId = activePhysicalCameraId
            val orient = computeCaptureOrientationDeg()
            if (chars == null || device == null || session == null) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to "Camera state unavailable"))
                }
                return@post
            }
            try {
                val zslFrames = if (isZslRingActive()) popMatchedZslFrames(2) else emptyList()
                val baseRes = zslFrames.firstOrNull()?.second ?: lastPreviewCaptureResult
                val baseExpNs = baseRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                    ?: lastAeExposureNs.coerceAtLeast(1_000_000L)
                val baseIso = baseRes?.get(CaptureResult.SENSOR_SENSITIVITY)
                    ?: lastAeIso.coerceAtLeast(50)
                val baseBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    (baseRes?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: lastAePostRawBoost)
                        .coerceIn(100, 1600)
                } else 100
                val clampedStops = hdrExtendStops.coerceIn(1, 10)
                val probeManualSlowNs = manualShutterNs?.takeIf { it > 100_000_000L }
                val (underExp, underIso, _) = computeBracketExposureSpec(baseExpNs, baseIso, -clampedStops, chars, baseBoost, probeManualSlowNs)
                val (overExp, overIso, _) = computeBracketExposureSpec(baseExpNs, baseIso, clampedStops, chars, baseBoost, probeManualSlowNs)
                val hwExpRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                val hwIsoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                val hwMaxExpNs = hwExpRange?.upper ?: 0L
                val hwMaxIso = hwIsoRange?.upper ?: 0
                val hwMaxBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    chars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)?.upper ?: 100
                } else 100
                val baseProd = (baseExpNs.toDouble() / 1_000_000_000.0) * baseIso.toDouble() * (baseBoost.toDouble() / 100.0)
                val overIdealProd = baseProd * 2.0.pow(clampedStops.toDouble())
                val overReqProd = (overExp.toDouble() / 1_000_000_000.0) * overIso.toDouble()
                val overHitHwCeiling = (hwMaxExpNs > 0L && hwMaxIso > 0) &&
                    ((overExp >= (hwMaxExpNs * 98L) / 100L && overIso >= (hwMaxIso * 98) / 100) ||
                        (overIdealProd > 1e-9 && overReqProd < overIdealProd * 0.85))

                fun buildProbeReq(expNs: Long, iso: Int): CaptureRequest {
                    val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                    req.addTarget(stillReader!!.surface)
                    applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                    req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF)
                    req.set(CaptureRequest.SENSOR_EXPOSURE_TIME, expNs)
                    req.set(CaptureRequest.SENSOR_SENSITIVITY, iso)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        try { req.set(CaptureRequest.CONTROL_POST_RAW_SENSITIVITY_BOOST, 100) } catch (_: Exception) {}
                    }
                    applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, true)
                    try { req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF) } catch (_: Exception) {}
                    return req.build()
                }

                val burstReqs = mutableListOf<CaptureRequest>()
                if (zslFrames.isEmpty()) {
                    burstReqs.add(buildProbeReq(baseExpNs, baseIso))
                    burstReqs.add(buildProbeReq(baseExpNs, baseIso))
                }
                burstReqs.add(buildProbeReq(underExp, underIso))
                burstReqs.add(buildProbeReq(overExp, overIso))

                val probeDone = AtomicBoolean(false)
                val targetTs = mutableSetOf<Long>()
                val imgsByTs = mutableMapOf<Long, ZslRawFrame>()
                val resByTs = mutableMapOf<Long, TotalCaptureResult>()
                val baseList = zslFrames.map { Pair(it.first, it.second) }.toMutableList()

                fun finishProbe(timedOut: Boolean) {
                    if (!probeDone.compareAndSet(false, true)) return
                    hdrBurstWaiting.set(false)
                    hdrBurstTimeoutRunnable?.let { handler.removeCallbacks(it) }
                    hdrBurstTimeoutRunnable = null
                    cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }

                    val ordered = synchronized(hdrBurstLock) {
                        val all = mutableListOf<Triple<String, ZslRawFrame, TotalCaptureResult>>()
                        baseList.forEach { all.add(Triple("zsl", it.first, it.second)) }
                        for (ts in hdrBurstTargetTimestamps.sorted()) {
                            val im = hdrBurstImagesByTs[ts]
                            val re = hdrBurstResultsByTs[ts]
                            if (im != null && re != null) {
                                all.add(Triple("burst", im, re))
                            }
                        }
                        val bMatch = all.count { it.first == "burst" }
                        val bExpect = hdrBurstExpected
                        hdrBurstBaseFrames = mutableListOf()
                        hdrBurstTargetTimestamps = mutableSetOf()
                        hdrBurstImagesByTs = mutableMapOf()
                        hdrBurstResultsByTs = mutableMapOf()
                        hdrBurstEarlyImages.clear()
                        hdrBurstCallback = null
                        hdrBurstCustomFinishHook = null
                        Triple(all.take(4), bMatch, bExpect)
                    }

                    val frames = ordered.first
                    val burstMatched = ordered.second
                    val burstExpected = ordered.third

                    ioExecutor.execute {
                        try {
                            val writeStartNs = System.nanoTime()
                            val stamp = SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date())
                            val cacheDir = File(activity.cacheDir, "camera_captures").apply { mkdirs() }
                            val paths = mutableListOf<String>()
                            val expProds = mutableListOf<Double>()
                            val details = mutableListOf<Map<String, Any?>>()

                            for ((idx, entry) in frames.withIndex()) {
                                val (srcTag, rf, tr) = entry
                                val expNs = (tr.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 10_000_000L).coerceAtLeast(1_000L)
                                val iso = (tr.get(CaptureResult.SENSOR_SENSITIVITY) ?: 100).coerceAtLeast(10)
                                val boost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                                    (tr.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: 100).coerceIn(100, 1600)
                                } else 100
                                val prod = (expNs.toDouble() / 1_000_000_000.0) * iso.toDouble() * (boost.toDouble() / 100.0)
                                val evFromBase = if (baseProd > 1e-9 && prod > 1e-9) log2(prod / baseProd) else 0.0

                                val fOut = if (idx == 0) {
                                    val dngFile = File(cacheDir, "pm_hdr_probe_${stamp}_0.dng")
                                    writeSingleZslRawDng(
                                        frame = rf,
                                        res = tr,
                                        outFile = dngFile,
                                        chars = chars,
                                        physId = physId,
                                        orient = orient,
                                        includeGps = false,
                                        previewSnap = null,
                                    )
                                    dngFile
                                } else {
                                    val pmFile = File(cacheDir, "pm_hdr_probe_${stamp}_$idx.pmraw")
                                    writePmRawBurstSidecar(
                                        frame = rf,
                                        res = tr,
                                        outFile = pmFile,
                                        chars = chars,
                                        exposureProduct = prod.toFloat(),
                                    )
                                    pmFile
                                }

                                // Sample little-endian 16-bit raw mean/max/p99.9 & effective white ratio
                                val bb = ByteBuffer.wrap(rf.bytes).order(ByteOrder.LITTLE_ENDIAN)
                                val totalPx = rf.width * rf.height
                                val step = max(1, totalPx / 8192)
                                val sampled = IntArray((totalPx / step) + 2)
                                var sumPx = 0.0
                                var maxPx = 0
                                var cntPx = 0
                                var pi = 0
                                while (pi < totalPx && cntPx < sampled.size) {
                                    val v = bb.getShort(pi * 2).toInt() and 0xFFFF
                                    sampled[cntPx] = v
                                    sumPx += v.toDouble()
                                    if (v > maxPx) maxPx = v
                                    cntPx++
                                    pi += step
                                }
                                val meanPx = if (cntPx > 0) sumPx / cntPx else 0.0
                                val p999Px = if (cntPx > 0) {
                                    java.util.Arrays.sort(sampled, 0, cntPx)
                                    sampled[((cntPx - 1) * 999) / 1000]
                                } else 0
                                val wl = chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL) ?: 0
                                val blPattern = chars.get(CameraCharacteristics.SENSOR_BLACK_LEVEL_PATTERN)
                                val blAvg = if (blPattern != null) {
                                    (blPattern.getOffsetForIndex(0, 0) + blPattern.getOffsetForIndex(0, 1) +
                                        blPattern.getOffsetForIndex(1, 0) + blPattern.getOffsetForIndex(1, 1)) / 4.0
                                } else 0.0
                                val effWhiteRatio = if (wl > 0 && maxPx > 0) {
                                    (p999Px.toDouble() / wl.toDouble()).coerceIn(0.0, 1.0)
                                } else 1.0
                                rf.release()

                                if (fOut.exists() && fOut.length() > 64) {
                                    paths.add(fOut.absolutePath)
                                    expProds.add(prod)
                                }
                                details.add(
                                    mapOf(
                                        "index" to idx,
                                        "source" to srcTag,
                                        "expNs" to expNs,
                                        "iso" to iso,
                                        "postRawBoost" to boost,
                                        "expProd" to prod,
                                        "evFromBase" to evFromBase,
                                        "fileBytes" to fOut.length(),
                                        "rawMean" to meanPx,
                                        "rawMax" to maxPx,
                                        "rawP999" to p999Px,
                                        "whiteLevel" to wl,
                                        "blackLevelAvg" to blAvg,
                                        "effectiveWhiteRatio" to effWhiteRatio,
                                    ),
                                )
                            }
                            val burstWriteMs = ((System.nanoTime() - writeStartNs) / 1_000_000L).coerceAtLeast(0L)

                            val maxBurstExpNs = details
                                .filter { it["source"] == "burst" }
                                .mapNotNull { (it["expNs"] as? Number)?.toLong() }
                                .maxOrNull() ?: 0L
                            val overHalClamped = overExp > baseExpNs && maxBurstExpNs > 0L &&
                                maxBurstExpNs < (overExp * 85L) / 100L

                            activity.runOnUiThread {
                                result.success(
                                    mapOf(
                                        "ok" to (paths.size >= 2),
                                        "activeSupportsRaw" to true,
                                        "zslBaseCount" to baseList.size,
                                        "burstExpected" to burstExpected,
                                        "burstMatched" to burstMatched,
                                        "timedOut" to timedOut,
                                        "antibandingMode" to antibandingMode,
                                        "baseExpNs" to baseExpNs,
                                        "baseIso" to baseIso,
                                        "baseBoost" to baseBoost,
                                        "underReqExpNs" to underExp,
                                        "underReqIso" to underIso,
                                        "overReqExpNs" to overExp,
                                        "overReqIso" to overIso,
                                        "hwMaxExpNs" to hwMaxExpNs,
                                        "hwMaxIso" to hwMaxIso,
                                        "hwMaxBoost" to hwMaxBoost,
                                        "overHitHwCeiling" to overHitHwCeiling,
                                        "overHalClamped" to overHalClamped,
                                        "burstWriteMs" to burstWriteMs,
                                        "sidecarFormat" to "pmraw",
                                        "framePaths" to paths,
                                        "exposureProducts" to expProds,
                                        "frameDetails" to details,
                                    ),
                                )
                            }
                        } catch (e: Exception) {
                            activity.runOnUiThread {
                                result.success(mapOf("ok" to false, "error" to (e.message ?: e.toString())))
                            }
                        }
                    }
                }

                synchronized(hdrBurstLock) {
                    hdrBurstBaseFrames = baseList
                    hdrBurstTargetTimestamps = targetTs
                    hdrBurstImagesByTs = imgsByTs
                    hdrBurstResultsByTs = resByTs
                    hdrBurstEarlyImages.clear()
                    hdrBurstExpected = burstReqs.size
                    hdrBurstIncludeGps = false
                    hdrBurstExtendStops = clampedStops
                    hdrBurstCallback = null
                    hdrBurstCustomFinishHook = { timedOut -> finishProbe(timedOut) }
                    hdrBurstWaiting.set(true)
                }

                pauseZslRawForBurst()
                val baseCnt = if (zslFrames.isEmpty()) 2L else 0L
                val totalExpMs = (baseCnt * (baseExpNs / 1_000_000L)) + (underExp / 1_000_000L) + (overExp / 1_000_000L)
                val probeTimeout = Runnable { finishProbe(true) }
                hdrBurstTimeoutRunnable = probeTimeout
                handler.postDelayed(probeTimeout, max(5500L, totalExpMs * 2L + 5000L))

                fun checkProbeReadyLocked() {
                    val matched = hdrBurstTargetTimestamps.count { ts ->
                        hdrBurstImagesByTs.containsKey(ts) && hdrBurstResultsByTs.containsKey(ts)
                    }
                    if (matched >= hdrBurstExpected) {
                        finishProbe(false)
                    }
                }

                session.captureBurst(burstReqs, object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureStarted(s: CameraCaptureSession, r: CaptureRequest, timestamp: Long, frameNumber: Long) {
                        synchronized(hdrBurstLock) {
                            if (hdrBurstWaiting.get()) {
                                hdrBurstTargetTimestamps.add(timestamp)
                                matchEarlyImagesForTimestampLocked(timestamp)
                                checkProbeReadyLocked()
                            }
                        }
                    }
                    override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, cr: TotalCaptureResult) {
                        synchronized(hdrBurstLock) {
                            if (hdrBurstWaiting.get()) {
                                val ts = cr.get(CaptureResult.SENSOR_TIMESTAMP)
                                if (ts != null) {
                                    hdrBurstTargetTimestamps.add(ts)
                                    hdrBurstResultsByTs[ts] = cr
                                    matchEarlyImagesForTimestampLocked(ts)
                                }
                                checkProbeReadyLocked()
                            }
                        }
                    }
                    override fun onCaptureFailed(s: CameraCaptureSession, r: CaptureRequest, f: android.hardware.camera2.CaptureFailure) {
                        synchronized(hdrBurstLock) {
                            if (hdrBurstWaiting.get()) {
                                hdrBurstExpected = (hdrBurstExpected - 1).coerceAtLeast(0)
                                checkProbeReadyLocked()
                            }
                        }
                    }
                }, handler)
            } catch (e: Exception) {
                hdrBurstCustomFinishHook = null
                hdrBurstWaiting.set(false)
                cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to (e.message ?: e.toString())))
                }
            }
        }
    }

    fun syncMergedDngToMediaStore(
        uriString: String,
        localPath: String,
        result: MethodChannel.Result,
        captureTimestampMs: Long? = null,
    ) {
        if (uriString.isBlank() || localPath.isBlank()) {
            result.success(false)
            return
        }
        ioExecutor.execute {
            val ok = try {
                val src = File(localPath)
                val expectedLen = if (src.exists()) src.length() else 0L
                val validTiffHeader = if (expectedLen >= 4096L) {
                    val hdr = ByteArray(4)
                    val readN = try {
                        src.inputStream().use { it.read(hdr) }
                    } catch (_: Exception) {
                        0
                    }
                    readN == 4 && (
                        (hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte() && hdr[2] == 0x2A.toByte() && hdr[3] == 0x00.toByte()) ||
                        (hdr[0] == 'M'.code.toByte() && hdr[1] == 'M'.code.toByte() && hdr[2] == 0x00.toByte() && hdr[3] == 0x2A.toByte())
                    )
                } else {
                    false
                }
                if (!validTiffHeader) {
                    android.util.Log.e("PhotonHDR", "syncMergedDngToMediaStore rejected invalid/truncated DNG: len=$expectedLen path=$localPath")
                    false
                } else {
                    val uri = Uri.parse(uriString)
                    val outStream = try {
                        activity.contentResolver.openOutputStream(uri, "wt")
                    } catch (_: Exception) {
                        null
                    } ?: activity.contentResolver.openOutputStream(uri, "w")
                    val wrote = outStream?.use { out ->
                        val copied = src.inputStream().use { input -> input.copyTo(out) }
                        out.flush()
                        if (copied != expectedLen) {
                            android.util.Log.e("PhotonHDR", "syncMergedDngToMediaStore byte mismatch: copied=$copied expected=$expectedLen")
                            false
                        } else {
                            true
                        }
                    } == true
                    if (wrote) {
                        try {
                            val cv = ContentValues().apply {
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                                }
                                if (captureTimestampMs != null && captureTimestampMs > 0L && uriString.contains("/images/")) {
                                    put(MediaStore.Images.Media.DATE_TAKEN, captureTimestampMs)
                                }
                            }
                            if (cv.size() > 0) {
                                activity.contentResolver.update(uri, cv, null, null)
                            }
                        } catch (e: Exception) {
                            android.util.Log.w("PhotonHDR", "syncMergedDngToMediaStore metadata/pending finalize warning: ${e.message}")
                        }
                    } else {
                        android.util.Log.e("PhotonHDR", "syncMergedDngToMediaStore wrote=false for $uri")
                    }
                    wrote
                }
            } catch (e: Exception) {
                android.util.Log.e("PhotonHDR", "syncMergedDngToMediaStore failed for $uriString: ${e.message}")
                false
            }
            activity.runOnUiThread { result.success(ok) }
        }
    }

    /**
     * Round 149: Commits a newly synthesized `.pmdng` file (from a non-RAW JPEG HDR burst)
     * into `Documents/PMCamera/` via MediaStore and returns its `content://` URI string.
     */
    fun commitFallbackJpegToMediaStore(
        localPath: String,
        fileName: String,
        result: MethodChannel.Result,
        captureTimestampMs: Long? = null,
    ) {
        if (localPath.isBlank() || fileName.isBlank()) {
            result.success("")
            return
        }
        ioExecutor.execute {
            val uriStr = try {
                val src = File(localPath)
                if (!src.exists() || src.length() < 128L) {
                    android.util.Log.e("PhotonHDR", "commitFallbackJpegToMediaStore rejected missing/empty JPEG: $localPath")
                    ""
                } else {
                    val ts = captureTimestampMs?.takeIf { it > 0L } ?: System.currentTimeMillis()
                    saveCaptureToPicturesPhotonMeteor(src, fileName, "image/jpeg", 0, ts)
                }
            } catch (e: Exception) {
                android.util.Log.e("PhotonHDR", "commitFallbackJpegToMediaStore failed for $fileName: ${e.message}")
                ""
            }
            activity.runOnUiThread { result.success(uriStr) }
        }
    }

    fun commitMergedPmdngToMediaStore(
        localPath: String,
        fileName: String,
        result: MethodChannel.Result,
        captureTimestampMs: Long? = null,
    ) {
        if (localPath.isBlank() || fileName.isBlank()) {
            result.success("")
            return
        }
        ioExecutor.execute {
            val uriStr = try {
                val src = File(localPath)
                val expectedLen = if (src.exists()) src.length() else 0L
                val validTiffHeader = if (expectedLen >= 4096L) {
                    val hdr = ByteArray(4)
                    val readN = try { src.inputStream().use { it.read(hdr) } } catch (_: Exception) { 0 }
                    readN == 4 && (
                        (hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte() && hdr[2] == 0x2A.toByte() && hdr[3] == 0x00.toByte()) ||
                        (hdr[0] == 'M'.code.toByte() && hdr[1] == 'M'.code.toByte() && hdr[2] == 0x00.toByte() && hdr[3] == 0x2A.toByte())
                    )
                } else {
                    false
                }
                if (!validTiffHeader) {
                    android.util.Log.e("PhotonHDR", "commitMergedPmdngToMediaStore rejected invalid/truncated PMDNG: len=$expectedLen path=$localPath")
                    ""
                } else {
                    val ts = captureTimestampMs?.takeIf { it > 0L } ?: System.currentTimeMillis()
                    saveRawCaptureToDocumentsPmCamera(src, fileName, ts)
                }
            } catch (e: Exception) {
                android.util.Log.e("PhotonHDR", "commitMergedPmdngToMediaStore failed for $fileName: ${e.message}")
                ""
            }
            activity.runOnUiThread { result.success(uriStr) }
        }
    }

    private fun dispatchStillWriteAsync(
        img: Image,
        res: TotalCaptureResult,
        cb: (Map<String, Any?>?, String?) -> Unit,
        chars: CameraCharacteristics,
        includeGps: Boolean,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ) {
        val physId = activePhysicalCameraId
        val isRaw = activeSupportsRaw
        val devRot = deviceRotationDeg
        val orient = computeCaptureOrientationDeg(devRot)
        val capturedAvgLinY = lastPreviewAvgLinY
        val previewSnap = lastPreviewSnapshot.get()
        val isFlashStill = flashCaptureActive || flashTorchActive || auxTorchActive || flashPrepState == FlashPrepState.READY
        val capturedPreviewNeutral = (if (isFlashStill) {
            flashCaptureNeutral ?: flashMeasuredNeutral ?: lastPreviewNeutral
        } else {
            lastPreviewNeutral
        })?.clone()
        val capturedPreviewAwbGains = (if (isFlashStill) {
            flashCaptureAwbGains ?: flashMeasuredAwbGains ?: lastPreviewAwbGains
        } else {
            lastPreviewAwbGains
        })?.clone()
        val capturedPreviewNeutralIsPhys = if (isFlashStill) {
            when {
                flashCaptureNeutral != null -> flashCaptureNeutralIsPhysical
                flashMeasuredNeutral != null -> flashMeasuredNeutralIsPhysical
                else -> lastPreviewNeutralIsPhysical
            }
        } else {
            lastPreviewNeutralIsPhysical
        }
        val ownerReader = stillReader
        retainStillReaderForImage(ownerReader)

        ioExecutor.execute {
            try {
                val stamp = SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date(captureTimestampMs))
                val ext = if (isRaw) "pmdng" else "jpg"
                val mime = if (isRaw) "application/octet-stream" else "image/jpeg"
                val fileName = "PM_$stamp.$ext"
                val cacheDir = File(activity.cacheDir, "camera_captures").apply { mkdirs() }
                val localFile = File(cacheDir, fileName)

                val w = img.width
                val h = img.height

                if (isRaw) {
                    val rawPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        res.physicalCameraTotalResults[physId]
                    } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        @Suppress("DEPRECATION")
                        res.physicalCameraResults[physId]
                    } else {
                        null
                    }
                    val physNeutral = rawPhysRes?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
                    val physNeutralValid = physNeutral != null && physNeutral.size == 3 &&
                        physNeutral.all { it.denominator != 0 && it.toDouble() > 1e-4 && it.toDouble().isFinite() }
                    val physHasCoreExif = rawPhysRes != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_SENSITIVITY) != null &&
                        rawPhysRes.get(CaptureResult.LENS_FOCAL_LENGTH) != null &&
                        rawPhysRes.get(CaptureResult.LENS_APERTURE) != null
                    // Prefer logical TotalCaptureResult when physical sub-result omits EXIF metadata
                    // so DngCreator writes complete ExposureTime/ISO/FNumber/FocalLength/DateTime tags;
                    // physical AsShotNeutral is still preserved via patchDngAsShotNeutralInPlace below.
                    val dngResult: CaptureResult = if (rawPhysRes != null && physNeutralValid && physHasCoreExif) {
                        rawPhysRes
                    } else {
                        res
                    }
                    val wbSourceResult: CaptureResult = if (rawPhysRes != null && physNeutralValid) rawPhysRes else res

                    val dng = DngCreator(chars, dngResult)
                    dng.setOrientation(sensorOrientToExif(orient))
                    dng.setDescription("Photon Meteor RAW")
                    if (includeGps) {
                        getLastKnownLocationSafe()?.let { dng.setLocation(it) }
                    }
                    previewSnap?.let { snap ->
                        try {
                            buildDngThumbnailBitmap(snap)?.let { bmp ->
                                dng.setThumbnail(bmp)
                                bmp.recycle()
                            }
                        } catch (_: Exception) {}
                    }
                    FileOutputStream(localFile).use { fos ->
                        dng.writeImage(fos, img)
                    }
                    dng.close()
                    try {
                        ensureDngExifMetadataInPlace(
                            dngFile = localFile,
                            chars = chars,
                            primaryResult = dngResult,
                            fallbackResult = res,
                            captureTimestampMs = captureTimestampMs,
                        )
                    } catch (_: Exception) {}

                    // Pure metadata AWB alignment: if HAL's STILL_CAPTURE SENSOR_NEUTRAL_COLOR_POINT
                    // is missing, degenerate, or jumped away from the live preview's converged AWB,
                    // patch DNG Tag 0xC628 (AsShotNeutral) with the live preview's AWB neutral.
                    try {
                        val alignedNeutral = resolvePreviewAlignedAsShotNeutral(
                            stillResult = wbSourceResult,
                            previewNeutral = capturedPreviewNeutral,
                            previewGains = capturedPreviewAwbGains,
                            previewNeutralIsPhysical = capturedPreviewNeutralIsPhys,
                        )
                        val wbR = activeWbGainR
                        val wbB = activeWbGainB
                        val hasUserWb = abs(wbR - 1.0) > 0.005 || abs(wbB - 1.0) > 0.005
                        // If DngCreator used logical `res` for full EXIF while physical neutral differed,
                        // make sure physical neutral is patched into the DNG.
                        var finalNeutral = alignedNeutral ?: if (wbSourceResult !== dngResult) {
                            extractValidNeutral(wbSourceResult)
                        } else {
                            null
                        }
                        if (hasUserWb) {
                            val baseNeutral = finalNeutral ?: extractValidNeutral(wbSourceResult)
                            if (baseNeutral != null) {
                                val adjR = baseNeutral[0] / wbR
                                val adjG = baseNeutral[1]
                                val adjB = baseNeutral[2] / wbB
                                val mx = max(adjR, max(adjG, adjB)).coerceAtLeast(1e-6)
                                finalNeutral = doubleArrayOf(adjR / mx, adjG / mx, adjB / mx)
                            }
                        }
                        if (finalNeutral != null) {
                            patchDngAsShotNeutralInPlace(localFile, finalNeutral)
                        }
                    } catch (_: Exception) {
                    }
                } else {
                    val buf = img.planes[0].buffer
                    val bytes = ByteArray(buf.remaining())
                    buf.get(bytes)
                    FileOutputStream(localFile).use { fos ->
                        fos.write(bytes)
                    }
                    // Guard against OEM HALs that ignore JPEG_ORIENTATION or write inconsistent UTC/missing EXIF timestamps
                    try {
                        val jExif = ExifInterface(localFile.absolutePath)
                        val curOri = jExif.getAttributeInt(
                            ExifInterface.TAG_ORIENTATION,
                            ExifInterface.ORIENTATION_UNDEFINED,
                        )
                        if (curOri == ExifInterface.ORIENTATION_UNDEFINED) {
                            jExif.setAttribute(
                                ExifInterface.TAG_ORIENTATION,
                                sensorOrientToExif(orient).toString(),
                            )
                        }
                        val localDtStr = SimpleDateFormat("yyyy:MM:dd HH:mm:ss", Locale.US).format(Date(captureTimestampMs))
                        val tzOffMin = java.util.TimeZone.getDefault().getOffset(captureTimestampMs) / 60000
                        val tzSign = if (tzOffMin >= 0) "+" else "-"
                        val tzAbs = abs(tzOffMin)
                        val tzOffsetStr = String.format(Locale.US, "%s%02d:%02d", tzSign, tzAbs / 60, tzAbs % 60)
                        jExif.setAttribute(ExifInterface.TAG_DATETIME, localDtStr)
                        jExif.setAttribute(ExifInterface.TAG_DATETIME_ORIGINAL, localDtStr)
                        jExif.setAttribute(ExifInterface.TAG_DATETIME_DIGITIZED, localDtStr)
                        jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME, tzOffsetStr)
                        jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME_ORIGINAL, tzOffsetStr)
                        jExif.setAttribute(ExifInterface.TAG_OFFSET_TIME_DIGITIZED, tzOffsetStr)
                        jExif.saveAttributes()
                    } catch (_: Exception) {}
                }
                img.close()

                // Persist to Pictures/Photon Meteor/PMCamera on ioExecutor first so Flutter
                // binds the real MediaStore content:// URI (onCaptureExposed has already unlocked
                // the shutter button immediately, so this adds 0ms to shutter lag).
                val mediaUri = try {
                    if (isRaw) {
                        saveRawCaptureToDocumentsPmCamera(localFile, fileName, captureTimestampMs)
                    } else {
                        saveCaptureToPicturesPhotonMeteor(localFile, fileName, mime, orient, captureTimestampMs)
                    }
                } catch (e: Exception) {
                    android.util.Log.e("PhotonCameraController", "saveCapture failed for $fileName: ${e.message}")
                    ""
                }
                cb.invoke(
                    mapOf(
                        "uri" to mediaUri,
                        "readablePath" to localFile.absolutePath,
                        "displayName" to fileName,
                        "isRaw" to isRaw,
                        "width" to w,
                        "height" to h,
                        "deviceOrientation" to devRot,
                        "previewAvgLinY" to capturedAvgLinY,
                        "previewRgba" to previewSnap?.rgba,
                        "previewFrameWidth" to (previewSnap?.width ?: 0),
                        "previewFrameHeight" to (previewSnap?.height ?: 0),
                        "capturedAtMs" to captureTimestampMs,
                    ),
                    null,
                )
            } catch (t: Throwable) {
                android.util.Log.e("PhotonCameraController", "dispatchStillWriteAsync failed: ${t.javaClass.simpleName}: ${t.message}")
                try { img.close() } catch (_: Throwable) {}
                cb.invoke(null, t.message ?: t.toString())
            } finally {
                releaseStillReaderForImage(ownerReader)
            }
        }
    }


    private fun extractValidNeutral(res: CaptureResult?): DoubleArray? {
        val raw = res?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT) ?: return null
        if (raw.size != 3) return null
        val vals = DoubleArray(3)
        for (i in 0 until 3) {
            if (raw[i].denominator == 0) return null
            val v = raw[i].toDouble()
            if (!v.isFinite() || v <= 1e-4 || v > 16.0) return null
            vals[i] = v
        }
        val g = vals[1]
        return doubleArrayOf(vals[0] / g, 1.0, vals[2] / g)
    }

    private fun extractValidAwbGains(res: CaptureResult?): DoubleArray? {
        val gains = res?.get(CaptureResult.COLOR_CORRECTION_GAINS) ?: return null
        val r = gains.red.toDouble()
        val g = 0.5 * (gains.greenEven.toDouble() + gains.greenOdd.toDouble())
        val b = gains.blue.toDouble()
        if (!r.isFinite() || !g.isFinite() || !b.isFinite() || r <= 1e-4 || g <= 1e-4 || b <= 1e-4) {
            return null
        }
        return doubleArrayOf(r / g, 1.0, b / g)
    }

    private fun isDegenerateUnitRgb(v: DoubleArray): Boolean =
        abs(v[0] - 1.0) < 0.025 && abs(v[1] - 1.0) < 0.025 && abs(v[2] - 1.0) < 0.025

    /**
     * Pure metadata-only AWB alignment between live preview and STILL_CAPTURE DNG.
     * Avoids any gray-world or scene-color bias by comparing only HAL AWB metadata
     * (SENSOR_NEUTRAL_COLOR_POINT and COLOR_CORRECTION_GAINS).
     * Returns a DNG-scaled AsShotNeutral [nR, nG, nB] (max <= 1.0) only when patching is warranted.
     */
    private fun resolvePreviewAlignedAsShotNeutral(
        stillResult: CaptureResult,
        previewNeutral: DoubleArray?,
        previewGains: DoubleArray?,
        previewNeutralIsPhysical: Boolean = lastPreviewNeutralIsPhysical,
    ): DoubleArray? {
        val stillNeutral = extractValidNeutral(stillResult)
        val previewGainsNeutral = previewGains?.takeIf { !isDegenerateUnitRgb(it) }?.let { g ->
            doubleArrayOf(1.0 / g[0], 1.0, 1.0 / g[2])
        }

        // Cross-sensor protection: on logical multi-cam fallback where preview ran on Main (e.g.
        // 12-bit DynBL ~256) while STILL RAW came from a different physical sensor (e.g. 10-bit
        // telephoto DynBL ~64), NEVER overwrite the physical sensor's valid AsShotNeutral with
        // the Main sensor's neutral!
        val stillDynBl = stillResult.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)?.firstOrNull()?.toDouble()
        val prevDynBl = lastPreviewDynBl
        val dynBlMismatch = stillDynBl != null && prevDynBl != null &&
            stillDynBl > 1.0 && prevDynBl > 1.0 &&
            (max(stillDynBl, prevDynBl) / min(stillDynBl, prevDynBl) > 1.35)
        val crossSensorMismatch = (activePhysicalCameraId != null && !previewNeutralIsPhysical) || dynBlMismatch

        // Case 1: Live preview reported a valid, non-degenerate SENSOR_NEUTRAL_COLOR_POINT.
        if (previewNeutral != null && !isDegenerateUnitRgb(previewNeutral)) {
            if (crossSensorMismatch && stillNeutral != null && !isDegenerateUnitRgb(stillNeutral)) {
                return null
            }
            val needPatch = stillNeutral == null ||
                isDegenerateUnitRgb(stillNeutral) ||
                abs(stillNeutral[0] - previewNeutral[0]) / max(previewNeutral[0], 1e-4) > 0.025 ||
                abs(stillNeutral[2] - previewNeutral[2]) / max(previewNeutral[2], 1e-4) > 0.025
            if (needPatch) {
                val m = max(previewNeutral[0], max(previewNeutral[1], previewNeutral[2])).coerceAtLeast(1e-6)
                return doubleArrayOf(previewNeutral[0] / m, previewNeutral[1] / m, previewNeutral[2] / m)
            }
            return null
        }

        // Case 2: Preview neutral was absent/unit, but preview COLOR_CORRECTION_GAINS are non-unit
        // and stillNeutral is missing or stuck at unit [1,1,1].
        if (previewGainsNeutral != null && (stillNeutral == null || isDegenerateUnitRgb(stillNeutral))) {
            val m = max(previewGainsNeutral[0], max(previewGainsNeutral[1], previewGainsNeutral[2])).coerceAtLeast(1e-6)
            return doubleArrayOf(
                previewGainsNeutral[0] / m,
                previewGainsNeutral[1] / m,
                previewGainsNeutral[2] / m,
            )
        }
        return null
    }

    /**
     * Updates TIFF IFD0 Tag 0xC628 (AsShotNeutral, 3x RATIONAL) in-place inside a DNG file
     * without disturbing any image data or other metadata tags.
     */
    /**
     * Supplements standard TIFF IFD0 (Make/Model/Software/DateTime) and ExifIFD (0x8769)
     * tags in-place inside a DNG file written by DngCreator, preserving all existing
     * RAW image data, SubIFDs, color matrices, AsShotNeutral, and GPSIFD.
     */
    private fun ensureDngExifMetadataInPlace(
        dngFile: File,
        chars: CameraCharacteristics,
        primaryResult: CaptureResult,
        fallbackResult: CaptureResult?,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ): Boolean {
        if (!dngFile.exists() || dngFile.length() < 16L) return false

        data class TiffEntry(
            val tag: Int,
            val type: Int,
            val count: Int,
            val rawValueOrOffset: ByteArray, // 4 bytes in file order
        )

        fun makeAscii(s: String): ByteArray {
            val b = s.toByteArray(Charsets.US_ASCII)
            return b + byteArrayOf(0)
        }

        fun makeShort(v: Int, order: ByteOrder): ByteArray =
            ByteBuffer.allocate(2).order(order).putShort((v and 0xFFFF).toShort()).array()

        fun makeRational(num: Long, den: Long, order: ByteOrder): ByteArray =
            ByteBuffer.allocate(8).order(order)
                .putInt(num.coerceIn(0L, 0xFFFFFFFFL).toInt())
                .putInt(den.coerceIn(1L, 0xFFFFFFFFL).toInt())
                .array()

        fun makeSRational(num: Int, den: Int, order: ByteOrder): ByteArray =
            ByteBuffer.allocate(8).order(order)
                .putInt(num)
                .putInt(if (den == 0) 1 else den)
                .array()

        fun readIfd(raf: RandomAccessFile, off: Long, order: ByteOrder): Pair<MutableList<TiffEntry>, Int> {
            val entries = mutableListOf<TiffEntry>()
            if (off <= 0L || off + 2L > raf.length()) return Pair(entries, 0)
            raf.seek(off)
            val cntBytes = ByteArray(2)
            raf.readFully(cntBytes)
            val count = ByteBuffer.wrap(cntBytes).order(order).short.toInt() and 0xFFFF
            val eBuf = ByteArray(12)
            for (i in 0 until count.coerceAtMost(512)) {
                val pos = off + 2L + i * 12L
                if (pos + 12L > raf.length()) break
                raf.seek(pos)
                raf.readFully(eBuf)
                val bb = ByteBuffer.wrap(eBuf).order(order)
                val tag = bb.getShort(0).toInt() and 0xFFFF
                val type = bb.getShort(2).toInt() and 0xFFFF
                val cnt = bb.getInt(4)
                val raw4 = eBuf.copyOfRange(8, 12)
                entries.add(TiffEntry(tag, type, cnt, raw4))
            }
            var nextIfd = 0
            val nextPos = off + 2L + count * 12L
            if (nextPos + 4L <= raf.length()) {
                raf.seek(nextPos)
                val nb = ByteArray(4)
                raf.readFully(nb)
                nextIfd = ByteBuffer.wrap(nb).order(order).getInt(0)
            }
            return Pair(entries, nextIfd)
        }

        RandomAccessFile(dngFile, "rw").use { raf ->
            val hdr = ByteArray(8)
            raf.seek(0L)
            raf.readFully(hdr)
            val order = when {
                hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte() -> ByteOrder.LITTLE_ENDIAN
                hdr[0] == 'M'.code.toByte() && hdr[1] == 'M'.code.toByte() -> ByteOrder.BIG_ENDIAN
                else -> return false
            }
            val hb = ByteBuffer.wrap(hdr).order(order)
            if ((hb.getShort(2).toInt() and 0xFFFF) != 42) return false
            val ifd0Off = hb.getInt(4).toLong() and 0xFFFFFFFFL
            val (ifd0, ifd0Next) = readIfd(raf, ifd0Off, order)
            if (ifd0.isEmpty()) return false

            val existingExifEntry = ifd0.firstOrNull { it.tag == 0x8769 }
            val existingExifOff = existingExifEntry?.let {
                ByteBuffer.wrap(it.rawValueOrOffset).order(order).getInt(0).toLong() and 0xFFFFFFFFL
            } ?: 0L
            val (exifIfd, _) = if (existingExifOff > 0L) readIfd(raf, existingExifOff, order) else Pair(mutableListOf(), 0)

            val appendedBlobs = mutableListOf<ByteArray>()
            var appendCursor = raf.length()
            if (appendCursor % 2L == 1L) {
                appendedBlobs.add(byteArrayOf(0))
                appendCursor += 1L
            }

            fun allocEntry(tag: Int, type: Int, count: Int, data: ByteArray): TiffEntry {
                return if (data.size <= 4) {
                    val inline = ByteArray(4)
                    data.copyInto(inline, 0, 0, data.size)
                    TiffEntry(tag, type, count, inline)
                } else {
                    val off = appendCursor
                    appendedBlobs.add(data)
                    appendCursor += data.size
                    if (data.size % 2 == 1) {
                        appendedBlobs.add(byteArrayOf(0))
                        appendCursor += 1L
                    }
                    val offBytes = ByteBuffer.allocate(4).order(order).putInt(off.toInt()).array()
                    TiffEntry(tag, type, count, offBytes)
                }
            }

            val nowStr = SimpleDateFormat("yyyy:MM:dd HH:mm:ss", Locale.US).format(Date(captureTimestampMs))
            val tzOffMin = java.util.TimeZone.getDefault().getOffset(captureTimestampMs) / 60000
            val tzSign = if (tzOffMin >= 0) "+" else "-"
            val tzAbs = abs(tzOffMin)
            val tzOffsetStr = String.format(Locale.US, "%s%02d:%02d", tzSign, tzAbs / 60, tzAbs % 60)
            val makeStr = Build.MANUFACTURER.ifBlank { "Android" }
            val modelStr = Build.MODEL.ifBlank { "Camera" }

            fun putIfMissing(list: MutableList<TiffEntry>, tag: Int, type: Int, count: Int, data: ByteArray) {
                if (list.none { it.tag == tag }) {
                    list.add(allocEntry(tag, type, count, data))
                }
            }

            fun putOrReplace(list: MutableList<TiffEntry>, tag: Int, type: Int, count: Int, data: ByteArray) {
                val entry = allocEntry(tag, type, count, data)
                val idx = list.indexOfFirst { it.tag == tag }
                if (idx >= 0) {
                    list[idx] = entry
                } else {
                    list.add(entry)
                }
            }

            val makeBytes = makeAscii(makeStr)
            val modelBytes = makeAscii(modelStr)
            val swBytes = makeAscii("Photon Meteor")
            val dtBytes = makeAscii(nowStr)
            val tzBytes = makeAscii(tzOffsetStr)
            putIfMissing(ifd0, 0x010F, 2, makeBytes.size, makeBytes)
            putIfMissing(ifd0, 0x0110, 2, modelBytes.size, modelBytes)
            putIfMissing(ifd0, 0x0131, 2, swBytes.size, swBytes)
            // Always overwrite DateTime with authoritative shutter local time (prevents DngCreator UTC drift)
            putOrReplace(ifd0, 0x0132, 2, dtBytes.size, dtBytes)
            val hasSubIfds = ifd0.any { it.tag == 0x014A }
            val newSubfileType = ifd0.firstOrNull { it.tag == 0x00FE }?.let {
                ByteBuffer.wrap(it.rawValueOrOffset).order(order).getInt(0)
            } ?: 0
            val ifd0IsRawImage = !hasSubIfds || newSubfileType == 0
            if (ifd0IsRawImage) {
                // Round 189 (A2.1): Patch WhiteLevel (0xC61D) with SENSOR_DYNAMIC_WHITE_LEVEL (API 24+)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    val dynWl = try {
                        primaryResult.get(CaptureResult.SENSOR_DYNAMIC_WHITE_LEVEL)
                            ?: fallbackResult?.get(CaptureResult.SENSOR_DYNAMIC_WHITE_LEVEL)
                    } catch (_: Exception) { null }
                    if (dynWl != null && dynWl in 256..65535) {
                        val wlBuf = ByteBuffer.allocate(4).order(order).putInt(dynWl).array()
                        val wlIdx = ifd0.indexOfFirst { it.tag == 0xC61D }
                        if (wlIdx >= 0) {
                            ifd0[wlIdx] = TiffEntry(0xC61D, 4, 1, wlBuf)
                        } else {
                            ifd0.add(TiffEntry(0xC61D, 4, 1, wlBuf))
                        }
                    }
                }
                // Round 189 (A2.2): Fallback-write NoiseProfile (0xC761) if DngCreator omitted it
                if (ifd0.none { it.tag == 0xC761 }) {
                    val np = try {
                        primaryResult.get(CaptureResult.SENSOR_NOISE_PROFILE)
                            ?: fallbackResult?.get(CaptureResult.SENSOR_NOISE_PROFILE)
                    } catch (_: Exception) { null }
                    if (np != null && np.isNotEmpty()) {
                        val npBuf = ByteBuffer.allocate(np.size * 16).order(order)
                        for (pair in np) {
                            npBuf.putDouble(pair.first.coerceAtLeast(0.0))
                            npBuf.putDouble(pair.second.coerceAtLeast(0.0))
                        }
                        ifd0.add(allocEntry(0xC761, 12, np.size * 2, npBuf.array()))
                    }
                }
                // Round 190: Fallback-write OpcodeList2 (0xC74D) GainMap from Camera2 LSC map if DngCreator omitted it
                // or wrote only an identity GainMap (common on logical multi-cam / ultrawide HALs).
                run {
                    val existing2Idx = ifd0.indexOfFirst { it.tag == 0xC74D }
                    var existing2Bytes: ByteArray? = null
                    var hasActiveGainMap = false
                    if (existing2Idx >= 0) {
                        val e2 = ifd0[existing2Idx]
                        val e2Len = e2.count
                        val e2Off = ByteBuffer.wrap(e2.rawValueOrOffset).order(order).getInt(0).toLong() and 0xFFFFFFFFL
                        if (e2Len >= 4 && e2Off > 0L && e2Off + e2Len <= raf.length()) {
                            val buf = ByteArray(e2Len)
                            raf.seek(e2Off)
                            raf.readFully(buf)
                            existing2Bytes = buf
                            hasActiveGainMap = opcodeListContainsActiveGainMap(buf)
                        }
                    }
                    if (!hasActiveGainMap) {
                        val imgW = ifd0.firstOrNull { it.tag == 0x0100 }?.let {
                            if (it.type == 3) ByteBuffer.wrap(it.rawValueOrOffset).order(order).getShort(0).toInt() and 0xFFFF
                            else ByteBuffer.wrap(it.rawValueOrOffset).order(order).getInt(0)
                        } ?: 0
                        val imgH = ifd0.firstOrNull { it.tag == 0x0101 }?.let {
                            if (it.type == 3) ByteBuffer.wrap(it.rawValueOrOffset).order(order).getShort(0).toInt() and 0xFFFF
                            else ByteBuffer.wrap(it.rawValueOrOffset).order(order).getInt(0)
                        } ?: 0
                        buildDngGainMapOpcodeList2(
                            chars = chars,
                            primaryResult = primaryResult,
                            fallbackResult = fallbackResult,
                            previewResult = lastPreviewCaptureResult,
                            imageWidth = imgW,
                            imageHeight = imgH,
                        )?.let { gmOpBytes ->
                            var wroteOpcode2 = false
                            if (existing2Idx < 0) {
                                ifd0.add(allocEntry(0xC74D, 7, gmOpBytes.size, gmOpBytes))
                                wroteOpcode2 = true
                            } else if (existing2Bytes != null) {
                                val merged2 = mergeOpcodeList3(existing2Bytes, gmOpBytes)
                                if (merged2 != null) {
                                    ifd0[existing2Idx] = allocEntry(0xC74D, 7, merged2.size, merged2)
                                    wroteOpcode2 = true
                                }
                            } else {
                                ifd0[existing2Idx] = allocEntry(0xC74D, 7, gmOpBytes.size, gmOpBytes)
                                wroteOpcode2 = true
                            }
                            if (wroteOpcode2) {
                                val verIdx = ifd0.indexOfFirst { it.tag == 0xC612 }
                                if (verIdx >= 0) {
                                    val v = ifd0[verIdx].rawValueOrOffset
                                    val major = v[0].toInt() and 0xFF
                                    val minor = v[1].toInt() and 0xFF
                                    if (major < 1 || (major == 1 && minor < 3)) {
                                        ifd0[verIdx] = TiffEntry(0xC612, 1, 4, byteArrayOf(1, 4, 0, 0))
                                    }
                                }
                            }
                        }
                    }
                }
                buildDngWarpRectilinearOpcodeList3(chars, primaryResult, fallbackResult)?.let { opBytes ->
                    var wroteOpcode3 = false
                    val existingIdx = ifd0.indexOfFirst { it.tag == 0xC74E }
                    if (existingIdx < 0) {
                        ifd0.add(allocEntry(0xC74E, 7, opBytes.size, opBytes))
                        wroteOpcode3 = true
                    } else {
                        val existingEntry = ifd0[existingIdx]
                        val existingLen = existingEntry.count
                        val existingOff = ByteBuffer.wrap(existingEntry.rawValueOrOffset).order(order).getInt(0).toLong() and 0xFFFFFFFFL
                        if (existingLen >= 4 && existingOff > 0L && existingOff + existingLen <= raf.length()) {
                            val existingBytes = ByteArray(existingLen)
                            raf.seek(existingOff)
                            raf.readFully(existingBytes)
                            if (!opcodeList3ContainsWarp(existingBytes)) {
                                val merged = mergeOpcodeList3(existingBytes, opBytes)
                                if (merged != null) {
                                    ifd0[existingIdx] = allocEntry(0xC74E, 7, merged.size, merged)
                                    wroteOpcode3 = true
                                }
                            }
                        }
                    }
                    if (wroteOpcode3) {
                        val verIdx = ifd0.indexOfFirst { it.tag == 0xC612 }
                        if (verIdx >= 0) {
                            val v = ifd0[verIdx].rawValueOrOffset
                            val major = v[0].toInt() and 0xFF
                            val minor = v[1].toInt() and 0xFF
                            if (major < 1 || (major == 1 && minor < 3)) {
                                ifd0[verIdx] = TiffEntry(0xC612, 1, 4, byteArrayOf(1, 4, 0, 0))
                            }
                        }
                    }
                }
            }

            val expNs = primaryResult.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                ?: fallbackResult?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                ?: lastAeExposureNs.takeIf { it > 0L }
            val rawIso = primaryResult.get(CaptureResult.SENSOR_SENSITIVITY)
                ?: fallbackResult?.get(CaptureResult.SENSOR_SENSITIVITY)
                ?: lastAeIso.takeIf { it > 0 }
            val boost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                primaryResult.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                    ?: fallbackResult?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                    ?: 100
            } else 100
            val effIso = rawIso?.let { (it.toDouble() * (boost.coerceIn(100, 1600) / 100.0)).roundToInt().coerceIn(1, 65535) }
            val fNum = primaryResult.get(CaptureResult.LENS_APERTURE)
                ?: fallbackResult?.get(CaptureResult.LENS_APERTURE)
                ?: chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_APERTURES)?.firstOrNull()
            val focalMm = primaryResult.get(CaptureResult.LENS_FOCAL_LENGTH)
                ?: fallbackResult?.get(CaptureResult.LENS_FOCAL_LENGTH)
                ?: chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)?.firstOrNull()

            if (expNs != null && expNs > 0L) {
                val expUs = (expNs / 1000L).coerceAtLeast(1L)
                putIfMissing(exifIfd, 0x829A, 5, 1, makeRational(expUs, 1_000_000L, order))
                val expSec = expNs / 1_000_000_000.0
                val tv = (-log2(expSec.coerceAtLeast(1e-7)) * 1000.0).roundToInt()
                putIfMissing(exifIfd, 0x9201, 10, 1, makeSRational(tv, 1000, order))
            }
            if (fNum != null && fNum > 0f) {
                putIfMissing(exifIfd, 0x829D, 5, 1, makeRational((fNum * 100.0).roundToInt().toLong(), 100L, order))
                val av = (2.0 * log2(fNum.toDouble()) * 1000.0).roundToInt().coerceAtLeast(0)
                putIfMissing(exifIfd, 0x9202, 5, 1, makeRational(av.toLong(), 1000L, order))
            }
            putIfMissing(exifIfd, 0x8822, 3, 1, makeShort(if (manualShutterNs != null) 1 else 2, order))
            if (effIso != null) {
                putIfMissing(exifIfd, 0x8827, 3, 1, makeShort(effIso, order))
            }
            putOrReplace(exifIfd, 0x9003, 2, dtBytes.size, dtBytes)
            putOrReplace(exifIfd, 0x9004, 2, dtBytes.size, dtBytes)
            putOrReplace(exifIfd, 0x9010, 2, tzBytes.size, tzBytes)
            putOrReplace(exifIfd, 0x9011, 2, tzBytes.size, tzBytes)
            putOrReplace(exifIfd, 0x9012, 2, tzBytes.size, tzBytes)
            val evStep = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: (1.0 / 3.0)
            val evBiasMilli = (evSteps * evStep * 1000.0).roundToInt()
            putIfMissing(exifIfd, 0x9204, 10, 1, makeSRational(evBiasMilli, 1000, order))
            if (focalMm != null && focalMm > 0f) {
                putIfMissing(exifIfd, 0x920A, 5, 1, makeRational((focalMm * 100.0).roundToInt().toLong(), 100L, order))
                val physSize = chars.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                if (physSize != null && physSize.width > 0f && physSize.height > 0f) {
                    val diag35 = hypot(36.0, 24.0)
                    val diagSensor = hypot(physSize.width.toDouble(), physSize.height.toDouble())
                    val eq35 = (focalMm * (diag35 / diagSensor)).roundToInt().coerceIn(1, 2000)
                    putIfMissing(exifIfd, 0xA405, 3, 1, makeShort(eq35, order))
                }
                val lensModel = "$modelStr ${String.format(Locale.US, "%.1f", focalMm)}mm" +
                    (if (fNum != null && fNum > 0f) " f/${String.format(Locale.US, "%.1f", fNum)}" else "")
                val lmBytes = makeAscii(makeStr)
                val lmodBytes = makeAscii(lensModel)
                putIfMissing(exifIfd, 0xA433, 2, lmBytes.size, lmBytes)
                putIfMissing(exifIfd, 0xA434, 2, lmodBytes.size, lmodBytes)
            }

            // Write new ExifIFD block at appendCursor
            exifIfd.sortBy { it.tag }
            val newExifOff = appendCursor
            val exifTableSize = 2 + exifIfd.size * 12 + 4
            val exifBuf = ByteBuffer.allocate(exifTableSize).order(order)
            exifBuf.putShort(exifIfd.size.toShort())
            for (e in exifIfd) {
                exifBuf.putShort(e.tag.toShort())
                exifBuf.putShort(e.type.toShort())
                exifBuf.putInt(e.count)
                exifBuf.put(e.rawValueOrOffset)
            }
            exifBuf.putInt(0)
            appendedBlobs.add(exifBuf.array())
            appendCursor += exifTableSize

            // Update or insert IFD0 tag 0x8769 (ExifIFD pointer)
            ifd0.removeAll { it.tag == 0x8769 }
            val exifPtrBytes = ByteBuffer.allocate(4).order(order).putInt(newExifOff.toInt()).array()
            ifd0.add(TiffEntry(0x8769, 4, 1, exifPtrBytes))
            ifd0.sortBy { it.tag }

            // Write new IFD0 block at appendCursor
            val newIfd0Off = appendCursor
            val ifd0TableSize = 2 + ifd0.size * 12 + 4
            val ifd0Buf = ByteBuffer.allocate(ifd0TableSize).order(order)
            ifd0Buf.putShort(ifd0.size.toShort())
            for (e in ifd0) {
                ifd0Buf.putShort(e.tag.toShort())
                ifd0Buf.putShort(e.type.toShort())
                ifd0Buf.putInt(e.count)
                ifd0Buf.put(e.rawValueOrOffset)
            }
            ifd0Buf.putInt(ifd0Next)
            appendedBlobs.add(ifd0Buf.array())

            // Flush appended blobs to end of file, then atomically update IFD0 offset at header[4..8]
            raf.seek(raf.length())
            for (b in appendedBlobs) {
                raf.write(b)
            }
            val ptrBuf = ByteBuffer.allocate(4).order(order).putInt(newIfd0Off.toInt()).array()
            raf.seek(4L)
            raf.write(ptrBuf)
            return true
        }
    }

    private fun patchDngAsShotNeutralInPlace(dngFile: File, neutral: DoubleArray): Boolean {
        if (!dngFile.exists() || neutral.size != 3) return false
        RandomAccessFile(dngFile, "rw").use { raf ->
            if (raf.length() < 16L) return false
            val hdr = ByteArray(8)
            raf.seek(0L)
            raf.readFully(hdr)
            val order = when {
                hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte() -> ByteOrder.LITTLE_ENDIAN
                hdr[0] == 'M'.code.toByte() && hdr[1] == 'M'.code.toByte() -> ByteOrder.BIG_ENDIAN
                else -> return false
            }
            val hb = ByteBuffer.wrap(hdr).order(order)
            val magic = hb.getShort(2).toInt() and 0xFFFF
            if (magic != 42) return false
            val ifdOffset = hb.getInt(4).toLong() and 0xFFFFFFFFL
            if (ifdOffset <= 0L || ifdOffset + 2L >= raf.length()) return false

            val countBytes = ByteArray(2)
            raf.seek(ifdOffset)
            raf.readFully(countBytes)
            val entryCount = ByteBuffer.wrap(countBytes).order(order).short.toInt() and 0xFFFF
            val entryBuf = ByteArray(12)
            for (i in 0 until entryCount) {
                val pos = ifdOffset + 2L + i * 12L
                if (pos + 12L > raf.length()) break
                raf.seek(pos)
                raf.readFully(entryBuf)
                val eb = ByteBuffer.wrap(entryBuf).order(order)
                val tag = eb.getShort(0).toInt() and 0xFFFF
                if (tag == 0xC628) {
                    val type = eb.getShort(2).toInt() and 0xFFFF
                    val count = eb.getInt(4)
                    val valueOffset = eb.getInt(8).toLong() and 0xFFFFFFFFL
                    // Type 5 = RATIONAL (2x uint32), count = 3 => 24 bytes
                    if (type == 5 && count == 3 && valueOffset + 24L <= raf.length()) {
                        val out = ByteBuffer.allocate(24).order(order)
                        val denom = 1_000_000
                        for (c in 0 until 3) {
                            val num = (neutral[c].coerceIn(0.01, 10.0) * denom).roundToInt().coerceAtLeast(1)
                            out.putInt(num)
                            out.putInt(denom)
                        }
                        raf.seek(valueOffset)
                        raf.write(out.array())
                        return true
                    }
                }
            }
        }
        return false
    }

    private fun computeCaptureOrientationDeg(devRot: Int = deviceRotationDeg): Int {
        return if (activeLensFacing == CameraCharacteristics.LENS_FACING_FRONT) {
            (sensorOrientation - devRot + 360) % 360
        } else {
            (sensorOrientation + devRot) % 360
        }
    }

    private fun isAfSupported(chars: CameraCharacteristics?): Boolean {
        if (chars == null) return true
        val minFocus = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE)
        if (minFocus != null && minFocus <= 0f) return false
        val modes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: return false
        return modes.any { it != CameraMetadata.CONTROL_AF_MODE_OFF }
    }

    /**
     * Converts Android Camera2 LENS_DISTORTION ([k1, k2, k3, p1, p2]) + LENS_INTRINSIC_CALIBRATION
     * into an Adobe DNG 1.3 OpcodeList3 (Tag 0xC74E) containing WarpRectilinear (Opcode ID=1, optional, big-endian).
     * Returns null if coefficients are missing, all-zero, or out of safe optical bounds.
     */
    private fun pickNonZeroDistortion(
        chars: CameraCharacteristics,
        primaryResult: CaptureResult?,
        fallbackResult: CaptureResult?,
    ): Pair<FloatArray, String>? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return null
        val candidates = listOf(
            "primaryResult" to primaryResult?.get(CaptureResult.LENS_DISTORTION),
            "fallbackResult" to fallbackResult?.get(CaptureResult.LENS_DISTORTION),
            "characteristics" to chars.get(CameraCharacteristics.LENS_DISTORTION),
        )
        for ((srcName, arr) in candidates) {
            if (arr != null && arr.size >= 5 && arr.all { it.isFinite() }) {
                val maxCoeff = max(
                    max(abs(arr[0].toDouble()), abs(arr[1].toDouble())),
                    max(abs(arr[2].toDouble()), max(abs(arr[3].toDouble()), abs(arr[4].toDouble())))
                )
                if (maxCoeff >= 1e-5) {
                    return arr to srcName
                }
            }
        }
        return null
    }

    private fun pickValidIntrinsics(
        chars: CameraCharacteristics,
        primaryResult: CaptureResult?,
        fallbackResult: CaptureResult?,
        active: Rect,
    ): Pair<DoubleArray, String>? {
        val candidates = listOf(
            "primaryResult" to primaryResult?.get(CaptureResult.LENS_INTRINSIC_CALIBRATION),
            "fallbackResult" to fallbackResult?.get(CaptureResult.LENS_INTRINSIC_CALIBRATION),
            "characteristics" to chars.get(CameraCharacteristics.LENS_INTRINSIC_CALIBRATION),
        )
        for ((srcName, arr) in candidates) {
            if (arr != null && arr.size >= 4 && arr.all { it.isFinite() } && arr[0] > 10f && arr[1] > 10f) {
                return doubleArrayOf(arr[0].toDouble(), arr[1].toDouble(), arr[2].toDouble(), arr[3].toDouble()) to srcName
            }
        }
        // Fallback: derive equivalent pinhole fx/fy/cx/cy from focal length + physical sensor size
        val focalMm = primaryResult?.get(CaptureResult.LENS_FOCAL_LENGTH)
            ?: fallbackResult?.get(CaptureResult.LENS_FOCAL_LENGTH)
            ?: chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)?.firstOrNull()
        val physSize = chars.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
        if (focalMm != null && focalMm > 0.1f && physSize != null && physSize.width > 0.1f && physSize.height > 0.1f) {
            val fx = (focalMm.toDouble() * active.width().toDouble()) / physSize.width.toDouble()
            val fy = (focalMm.toDouble() * active.height().toDouble()) / physSize.height.toDouble()
            val cx = active.left.toDouble() + active.width().toDouble() * 0.5
            val cy = active.top.toDouble() + active.height().toDouble() * 0.5
            if (fx > 10.0 && fy > 10.0 && fx.isFinite() && fy.isFinite()) {
                return doubleArrayOf(fx, fy, cx, cy) to "focal_fallback"
            }
        }
        return null
    }

    /**
     * Round 190: Returns true if a DNG OpcodeList (`0xC74D` / `0xC74E`) already contains at least one
     * `GainMap` (Opcode ID = 9) with non-identity gain values (`|g - 1.0| > 0.015`).
     */
    private fun opcodeListContainsActiveGainMap(bytes: ByteArray): Boolean {
        if (bytes.size < 4) return false
        val bb = ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN)
        val numOpcodes = bb.getInt(0)
        if (numOpcodes <= 0 || numOpcodes > 64) return false
        var pos = 4
        for (i in 0 until numOpcodes) {
            if (pos + 16 > bytes.size) break
            val opcodeId = bb.getInt(pos)
            val paramSize = bb.getInt(pos + 12)
            val pStart = pos + 16
            if (paramSize < 0 || pStart + paramSize > bytes.size) break
            if (opcodeId == 9 && paramSize >= 76) {
                val pointsV = bb.getInt(pStart + 32)
                val pointsH = bb.getInt(pStart + 36)
                val mapPlanes = bb.getInt(pStart + 72)
                if (pointsV in 1..256 && pointsH in 1..256 && mapPlanes in 1..4) {
                    val gainCount = pointsV * pointsH * mapPlanes
                    val gainsOff = pStart + 76
                    if (gainsOff + gainCount * 4 <= pStart + paramSize) {
                        for (gIdx in 0 until gainCount) {
                            val g = bb.getFloat(gainsOff + gIdx * 4)
                            if (g.isFinite() && kotlin.math.abs(g - 1.0f) > 0.015f) {
                                return true
                            }
                        }
                    }
                }
            }
            pos = pStart + paramSize
        }
        return false
    }

    /**
     * Round 190: Encodes Camera2 `STATISTICS_LENS_SHADING_CORRECTION_MAP` into an Adobe DNG 1.3
     * `OpcodeList2` (Tag `0xC74D`) containing 4 Bayer-channel `GainMap` opcodes (Opcode ID = 9,
     * big-endian, optional flag = 1, `rowPitch = 2, colPitch = 2`).
     */
    private fun buildDngGainMapOpcodeList2(
        chars: CameraCharacteristics,
        primaryResult: CaptureResult?,
        fallbackResult: CaptureResult?,
        previewResult: CaptureResult?,
        imageWidth: Int,
        imageHeight: Int,
    ): ByteArray? {
        val candidates = listOfNotNull(
            try { primaryResult?.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) } catch (_: Exception) { null },
            try { fallbackResult?.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) } catch (_: Exception) { null },
            try { previewResult?.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) } catch (_: Exception) { null },
        )
        val lsc = candidates.firstOrNull { m ->
            if (m.rowCount < 2 || m.columnCount < 2) return@firstOrNull false
            var maxDev = 0f
            for (r in 0 until m.rowCount) {
                for (c in 0 until m.columnCount) {
                    for (ch in 0..3) {
                        val g = m.getGainFactor(ch, c, r)
                        if (g.isFinite()) {
                            val dev = kotlin.math.abs(g - 1.0f)
                            if (dev > maxDev) maxDev = dev
                        }
                    }
                }
            }
            maxDev > 0.015f
        } ?: return null

        val activeArr = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
        val w = if (imageWidth > 0) imageWidth else (activeArr?.width() ?: return null)
        val h = if (imageHeight > 0) imageHeight else (activeArr?.height() ?: return null)
        if (w < 4 || h < 4) return null

        val rows = lsc.rowCount
        val cols = lsc.columnCount
        val spacingV = 1.0 / (rows - 1).coerceAtLeast(1).toDouble()
        val spacingH = 1.0 / (cols - 1).coerceAtLeast(1).toDouble()

        // Map Camera2 RggbChannelVector indices (0=R, 1=Geven, 2=Godd, 3=B) to Bayer 2x2 (top, left)
        val cfa = chars.get(CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT)
            ?: CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_RGGB
        // Each entry: Triple(topOffset, leftOffset, lscChannelIdx)
        val quadOrder: List<Triple<Int, Int, Int>> = when (cfa) {
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GRBG -> listOf(
                Triple(0, 0, 1), Triple(0, 1, 0), Triple(1, 0, 3), Triple(1, 1, 2),
            )
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GBRG -> listOf(
                Triple(0, 0, 2), Triple(0, 1, 3), Triple(1, 0, 0), Triple(1, 1, 1),
            )
            CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_BGGR -> listOf(
                Triple(0, 0, 3), Triple(0, 1, 2), Triple(1, 0, 1), Triple(1, 1, 0),
            )
            else -> listOf( // RGGB default
                Triple(0, 0, 0), Triple(0, 1, 1), Triple(1, 0, 2), Triple(1, 1, 3),
            )
        }

        val gainCount = rows * cols
        val paramSize = 76 + gainCount * 4
        val perOpcodeBytes = 16 + paramSize
        val totalBytes = 4 + 4 * perOpcodeBytes
        val buf = ByteBuffer.allocate(totalBytes).order(ByteOrder.BIG_ENDIAN)
        buf.putInt(4) // 4 Bayer sub-channel GainMap opcodes

        for ((topOff, leftOff, chIdx) in quadOrder) {
            buf.putInt(9) // Opcode ID = 9 (Adobe DNG 1.3 GainMap)
            buf.putInt(0x01030000) // DNG 1.3.0.0
            buf.putInt(1) // flags = 1 (Optional)
            buf.putInt(paramSize)
            buf.putInt(topOff) // top
            buf.putInt(leftOff) // left
            buf.putInt(h) // bottom
            buf.putInt(w) // right
            buf.putInt(0) // plane
            buf.putInt(1) // planes
            buf.putInt(2) // rowPitch
            buf.putInt(2) // colPitch
            buf.putInt(rows) // mapPointsV
            buf.putInt(cols) // mapPointsH
            buf.putDouble(spacingV) // mapSpacingV
            buf.putDouble(spacingH) // mapSpacingH
            buf.putDouble(0.0) // mapOriginV
            buf.putDouble(0.0) // mapOriginH
            buf.putInt(1) // mapPlanes
            for (r in 0 until rows) {
                for (c in 0 until cols) {
                    val g = lsc.getGainFactor(chIdx, c, r)
                    buf.putFloat(if (g.isFinite() && g > 0.05f) g.coerceIn(0.5f, 8.0f) else 1.0f)
                }
            }
        }
        return buf.array()
    }

    private fun opcodeList3ContainsWarp(bytes: ByteArray): Boolean {
        if (bytes.size < 4) return false
        val bb = ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN)
        val numOpcodes = bb.getInt(0)
        if (numOpcodes <= 0 || numOpcodes > 64) return false
        var pos = 4
        for (i in 0 until numOpcodes) {
            if (pos + 16 > bytes.size) break
            val opcodeId = bb.getInt(pos)
            val paramSize = bb.getInt(pos + 12)
            if (opcodeId == 1 || opcodeId == 2 || opcodeId == 14) return true
            if (paramSize < 0 || pos + 16 + paramSize > bytes.size) break
            pos += 16 + paramSize
        }
        return false
    }

    private fun mergeOpcodeList3(existing: ByteArray, singleNew: ByteArray): ByteArray? {
        if (existing.size < 4 || singleNew.size <= 4) return null
        val existingCount = ByteBuffer.wrap(existing, 0, 4).order(ByteOrder.BIG_ENDIAN).int
        val newCount = ByteBuffer.wrap(singleNew, 0, 4).order(ByteOrder.BIG_ENDIAN).int
        if (existingCount < 0 || existingCount > 60 || newCount <= 0) return null
        val out = ByteArray(existing.size + (singleNew.size - 4))
        ByteBuffer.wrap(out, 0, 4).order(ByteOrder.BIG_ENDIAN).putInt(existingCount + newCount)
        existing.copyInto(out, 4, 4, existing.size)
        singleNew.copyInto(out, existing.size, 4, singleNew.size)
        return out
    }

    private fun buildDngWarpRectilinearOpcodeList3(
        chars: CameraCharacteristics,
        primaryResult: CaptureResult?,
        fallbackResult: CaptureResult?,
    ): ByteArray? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return null
        val (dist, _) = pickNonZeroDistortion(chars, primaryResult, fallbackResult) ?: return null
        val k1 = dist[0].toDouble()
        val k2 = dist[1].toDouble()
        val k3 = dist[2].toDouble()
        val p1 = dist[3].toDouble()
        val p2 = dist[4].toDouble()

        val active = chars.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
            ?: chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            ?: return null
        if (active.width() <= 0 || active.height() <= 0) return null

        val (intr, _) = pickValidIntrinsics(chars, primaryResult, fallbackResult, active) ?: return null
        val fx = intr[0]
        val fy = intr[1]
        val cx = intr[2]
        val cy = intr[3]

        val cxNorm = ((cx - active.left.toDouble()) / active.width().toDouble()).coerceIn(0.2, 0.8)
        val cyNorm = ((cy - active.top.toDouble()) / active.height().toDouble()).coerceIn(0.2, 0.8)
        val mx = max(cx - active.left.toDouble(), active.right.toDouble() - cx)
        val my = max(cy - active.top.toDouble(), active.bottom.toDouble() - cy)
        val mPx = hypot(mx, my)
        val fAvg = 0.5 * (fx + fy)
        val s = (mPx / fAvg).coerceIn(0.1, 3.0)
        val s2 = s * s
        val s4 = s2 * s2
        val s6 = s4 * s2

        val kr0 = 1.0
        val kr1 = k1 * s2
        val kr2 = k2 * s4
        val kr3 = k3 * s6
        val kt0 = p1 * s
        val kt1 = p2 * s

        // Sanity guard: verify radial scale stays within [0.75, 1.35] across r in [0, 1]
        for (i in 0..16) {
            val r = i / 16.0
            val r2 = r * r
            val sc = kr0 + kr1 * r2 + kr2 * r2 * r2 + kr3 * r2 * r2 * r2
            if (!sc.isFinite() || sc < 0.75 || sc > 1.35) return null
        }

        // Adobe DNG OpcodeList3 (always BIG_ENDIAN): 4 (count) + 16 (opcode header) + 68 (WarpRectilinear params) = 88 bytes
        val buf = ByteBuffer.allocate(88).order(ByteOrder.BIG_ENDIAN)
        buf.putInt(1) // numOpcodes
        buf.putInt(1) // Opcode ID = 1 (Adobe DNG 1.3 WarpRectilinear)
        buf.putInt(0x01030000) // DNG spec version 1.3.0.0
        buf.putInt(1) // flags = 1 (Optional: external readers without WarpRectilinear safely skip it)
        buf.putInt(68) // paramSize = 4 (planes) + 48 (6 doubles) + 16 (cx, cy)
        buf.putInt(1) // planes = 1 (shared across R/G/B)
        buf.putDouble(kr0)
        buf.putDouble(kr1)
        buf.putDouble(kr2)
        buf.putDouble(kr3)
        buf.putDouble(kt0)
        buf.putDouble(kt1)
        buf.putDouble(cxNorm)
        buf.putDouble(cyNorm)
        return buf.array()
    }

    private fun appendDistortionDiag(
        sb: StringBuilder,
        chars: CameraCharacteristics,
        primaryRes: CaptureResult?,
        fallbackRes: CaptureResult?,
    ) {
        sb.appendLine("--- Lens Distortion Capability & Metadata ---")
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) {
            sb.appendLine("  API < 28 (LENS_DISTORTION unavailable)")
            return
        }
        val modes = chars.get(CameraCharacteristics.DISTORTION_CORRECTION_AVAILABLE_MODES)
        val modeNames = modes?.map {
            when (it) {
                CameraMetadata.DISTORTION_CORRECTION_MODE_OFF -> "OFF"
                CameraMetadata.DISTORTION_CORRECTION_MODE_FAST -> "FAST"
                CameraMetadata.DISTORTION_CORRECTION_MODE_HIGH_QUALITY -> "HIGH_QUALITY"
                else -> it.toString()
            }
        }?.joinToString(",") ?: "none"
        val pickedDist = pickNonZeroDistortion(chars, primaryRes, fallbackRes)
        val activeArr = chars.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
            ?: chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
        val pickedIntr = if (activeArr != null && activeArr.width() > 0 && activeArr.height() > 0) {
            pickValidIntrinsics(chars, primaryRes, fallbackRes, activeArr)
        } else null
        val preArr = chars.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
        val opBytes = buildDngWarpRectilinearOpcodeList3(chars, primaryRes, fallbackRes)
        val distStr = pickedDist?.first?.joinToString(", ") { String.format(Locale.US, "%.5f", it) } ?: "null/zero"
        val intrStr = pickedIntr?.first?.joinToString(", ") { String.format(Locale.US, "%.1f", it) } ?: "null/zero"
        val preStr = if (preArr != null) "${preArr.width()}x${preArr.height()}" else "null"
        sb.appendLine("  DistortionModes=[$modeNames] | PreCorrectionArray=$preStr | OpcodeList3Ready=${opBytes != null} (${opBytes?.size ?: 0}B)")
        sb.appendLine("  LENS_DISTORTION(${pickedDist?.second ?: "none"})=[$distStr]")
        sb.appendLine("  LENS_INTRINSIC_CALIBRATION(${pickedIntr?.second ?: "none"})=[$intrStr]")
    }

    private fun sensorOrientToExif(deg: Int, orientFix: String = activeOrientationFix): Int {
        val normDeg = ((deg % 360) + 360) % 360
        return when (orientFix) {
            "rotate180" -> when ((normDeg + 180) % 360) {
                90 -> ExifInterface.ORIENTATION_ROTATE_90
                180 -> ExifInterface.ORIENTATION_ROTATE_180
                270 -> ExifInterface.ORIENTATION_ROTATE_270
                else -> ExifInterface.ORIENTATION_NORMAL
            }
            "flipV" -> when (normDeg) {
                90 -> ExifInterface.ORIENTATION_TRANSVERSE
                180 -> ExifInterface.ORIENTATION_FLIP_HORIZONTAL
                270 -> ExifInterface.ORIENTATION_TRANSPOSE
                else -> ExifInterface.ORIENTATION_FLIP_VERTICAL
            }
            "flipH" -> when (normDeg) {
                90 -> ExifInterface.ORIENTATION_TRANSPOSE
                180 -> ExifInterface.ORIENTATION_FLIP_VERTICAL
                270 -> ExifInterface.ORIENTATION_TRANSVERSE
                else -> ExifInterface.ORIENTATION_FLIP_HORIZONTAL
            }
            else -> when (normDeg) {
                90 -> ExifInterface.ORIENTATION_ROTATE_90
                180 -> ExifInterface.ORIENTATION_ROTATE_180
                270 -> ExifInterface.ORIENTATION_ROTATE_270
                else -> ExifInterface.ORIENTATION_NORMAL
            }
        }
    }

    private fun buildDngThumbnailBitmap(snap: SubPreviewFrame): Bitmap? {
        if (snap.width <= 0 || snap.height <= 0 || snap.rgba.size < snap.width * snap.height * 4) return null
        val bmp = Bitmap.createBitmap(snap.width, snap.height, Bitmap.Config.ARGB_8888)
        bmp.copyPixelsFromBuffer(ByteBuffer.wrap(snap.rgba))
        return bmp
    }

    @SuppressLint("MissingPermission")
    private fun warmUpLocationAsync() {
        val fine = ContextCompat.checkSelfPermission(activity, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val coarse = ContextCompat.checkSelfPermission(activity, Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
        if (!fine && !coarse) return
        val lm = activity.getSystemService(Context.LOCATION_SERVICE) as? LocationManager ?: return
        val existing = getLastKnownLocationSafe()
        if (existing != null) {
            cachedLocation = existing
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try { locationCancelSignal?.cancel() } catch (_: Exception) {}
            val signal = CancellationSignal()
            locationCancelSignal = signal
            val provider = when {
                fine && lm.isProviderEnabled(LocationManager.GPS_PROVIDER) -> LocationManager.GPS_PROVIDER
                lm.isProviderEnabled(LocationManager.NETWORK_PROVIDER) -> LocationManager.NETWORK_PROVIDER
                else -> LocationManager.PASSIVE_PROVIDER
            }
            try {
                lm.getCurrentLocation(provider, signal, ioExecutor) { loc ->
                    if (loc != null) {
                        val cur = cachedLocation
                        if (cur == null || loc.time >= cur.time) {
                            cachedLocation = loc
                        }
                    }
                }
            } catch (_: Exception) {}
        }
    }

    @SuppressLint("MissingPermission")
    private fun getLastKnownLocationSafe(): Location? {
        val fine = ContextCompat.checkSelfPermission(activity, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val coarse = ContextCompat.checkSelfPermission(activity, Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
        if (!fine && !coarse) return null
        val lm = activity.getSystemService(Context.LOCATION_SERVICE) as? LocationManager ?: return null
        val providers = listOf(LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER, LocationManager.PASSIVE_PROVIDER)
        var best: Location? = cachedLocation
        for (p in providers) {
            try {
                val loc = lm.getLastKnownLocation(p) ?: continue
                if (best == null || loc.time > best.time) {
                    best = loc
                }
            } catch (_: Exception) {
            }
        }
        if (best != null) cachedLocation = best
        return best
    }

    private fun reservePendingCaptureInPicturesPhotonMeteor(
        fileName: String,
        mimeType: String,
        orientationDeg: Int = 0,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return ""
        val resolver = activity.contentResolver
        val nowMs = captureTimestampMs.takeIf { it > 0L } ?: System.currentTimeMillis()
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, fileName)
            put(MediaStore.MediaColumns.MIME_TYPE, mimeType)
            put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_PICTURES}/Photon Meteor/PMCamera")
            put(MediaStore.Images.Media.DATE_TAKEN, nowMs)
            put(MediaStore.Images.Media.ORIENTATION, orientationDeg)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val collection = MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        val uri: Uri = resolver.insert(collection, values)
            ?: throw IllegalStateException("MediaStore pending insert returned null for $fileName")
        return uri.toString()
    }

    /**
     * Round 118: Persist Photon Meteor HDR RAW files as `.pmdng` (standard DNG 1.4 32-bit float
     * payload) into `Documents/Photon Meteor/PMCamera` via MediaStore.Files with
     * `application/octet-stream` so Android Gallery & third-party photo apps never index them as
     * broken white/blank images, while users can still browse/copy them from File Manager / USB
     * (and rename `.pmdng` -> `.dng` for desktop Camera Raw / Lightroom).
     */
    private fun saveRawCaptureToDocumentsPmCamera(
        srcFile: File,
        fileName: String,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ): String {
        val resolver = activity.contentResolver
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, fileName)
                put(MediaStore.MediaColumns.MIME_TYPE, "application/octet-stream")
                put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_DOCUMENTS}/Photon Meteor/PMCamera")
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val collection = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val uri: Uri = resolver.insert(collection, values)
                ?: throw IllegalStateException("MediaStore.Files insert returned null for $fileName")
            try {
                resolver.openOutputStream(uri)?.use { out ->
                    srcFile.inputStream().use { inp -> inp.copyTo(out) }
                } ?: throw IllegalStateException("Cannot open output stream for $uri")
                val done = ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                }
                resolver.update(uri, done, null, null)
            } catch (e: Exception) {
                try { resolver.delete(uri, null, null) } catch (_: Exception) {}
                throw e
            }
            return uri.toString()
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS),
                "Photon Meteor/PMCamera",
            )
            if (!dir.exists()) dir.mkdirs()
            val dst = File(dir, fileName)
            srcFile.copyTo(dst, overwrite = true)
            if (captureTimestampMs > 0L) {
                try { dst.setLastModified(captureTimestampMs) } catch (_: Exception) {}
            }
            return dst.absolutePath
        }
    }

    private fun saveCaptureToPicturesPhotonMeteor(
        srcFile: File,
        fileName: String,
        mimeType: String,
        orientationDeg: Int = 0,
        captureTimestampMs: Long = System.currentTimeMillis(),
    ): String {
        val resolver = activity.contentResolver
        val nowMs = captureTimestampMs.takeIf { it > 0L } ?: System.currentTimeMillis()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, fileName)
                put(MediaStore.MediaColumns.MIME_TYPE, mimeType)
                put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_PICTURES}/Photon Meteor/PMCamera")
                put(MediaStore.Images.Media.DATE_TAKEN, nowMs)
                put(MediaStore.Images.Media.ORIENTATION, orientationDeg)
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val collection = MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val uri: Uri = resolver.insert(collection, values)
                ?: throw IllegalStateException("MediaStore insert returned null for $fileName")
            try {
                resolver.openOutputStream(uri)?.use { out ->
                    srcFile.inputStream().use { inp -> inp.copyTo(out) }
                } ?: throw IllegalStateException("Cannot open output stream for $uri")
                val done = ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                }
                resolver.update(uri, done, null, null)
                try {
                    val ts = ContentValues().apply {
                        put(MediaStore.Images.Media.DATE_TAKEN, nowMs)
                    }
                    resolver.update(uri, ts, null, null)
                } catch (_: Exception) {}
            } catch (e: Exception) {
                resolver.delete(uri, null, null)
                throw e
            }
            return uri.toString()
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES),
                "Photon Meteor/PMCamera",
            )
            if (!dir.exists()) dir.mkdirs()
            val dst = File(dir, fileName)
            srcFile.copyTo(dst, overwrite = true)
            return dst.absolutePath
        }
    }

    fun closeCamera(result: MethodChannel.Result? = null, expectedGeneration: Long? = null) {
        if (expectedGeneration != null && expectedGeneration > 0L) {
            // Atomic CAS guard: if a newer page/session has already opened the camera,
            // ignore this stale close request from a departing route's dispose().
            if (!openGeneration.compareAndSet(expectedGeneration, expectedGeneration + 1L)) {
                activity.runOnUiThread { result?.success(false) }
                return
            }
        } else {
            openGeneration.incrementAndGet()
        }
        previewFirstFrameEmittedGen = -1L
        activity.runOnUiThread { stopOrientationListenerOnUi() }
        val handler = cameraHandler
        if (handler == null) {
            resetExposureAndAfStateForNewSession()
            activity.runOnUiThread { result?.success(true) }
            return
        }
        handler.post {
            // Reset all manual exposure, EV, and AF/AE lock state when exiting the camera so
            // every subsequent entry starts fresh in Auto AE rather than inheriting a locked session.
            resetExposureAndAfStateForNewSession()
            // Keep textureEntry alive across normal close/reopen cycles to eliminate
            // cross-thread SurfaceTexture release races ("Surface was abandoned").
            // textureEntry is released only in dispose() when the Activity tears down.
            closeCameraInternal(releaseTexture = false)
            activity.runOnUiThread { result?.success(true) }
        }
    }

    private fun resetExposureAndAfStateForNewSession() {
        cancelSplitAeRelock()
        cameraHandler?.removeCallbacks(applyManualShutterRunnable)
        cameraHandler?.removeCallbacks(applyManualIsoRunnable)
        clearAutoDarkSlowShutter()
        resetPriorityAeStateLocked()
        manualShutterNs = null
        manualIso = null
        pendingManualShutterNs = null
        pendingManualIso = null
        hasPendingManualShutter = false
        hasPendingManualIso = false
        evSteps = 0
        manualAnchorEvSteps = 0
        autoMeterBiasSteps = 0
        lastAutoMeterAdjustMs = 0L
        lockMode = AfAeLockMode.AUTO
        afRegion = null
        aeRegions = null
        lockedLumaGrid = null
        tapLockChangeStreak = 0
        lastAutoAeHasTelemetry = false
        lastAutoAeExposureNs = 0L
        lastAutoAeIso = 0
        lastAutoAePostRawBoost = 100
        spotAeHalPreviewMaxExpNs = Long.MAX_VALUE
        for (i in previewExpRing.indices) {
            previewExpRing[i] = null
        }
        resetTapMotionUnlockState()
        clearLockedAeSnapshot()
    }

    private fun closeCameraInternal(releaseTexture: Boolean): Boolean {
        val hadActiveCamera = cameraDevice != null || captureSession != null
        resetFlashStateLocked(notify = false)
        cancelSplitAeRelock()
        lastPushedIso = 0
        lastPushedExposureNs = 0L
        lastPreviewNeutral = null
        lastPreviewAwbGains = null
        lastPreviewCaptureResult = null
        lastPreviewTonemapRemapU8 = null
        lastPreviewTonemapLinLut = null
        lastPreviewTonemapPoints = 0
        lastPreviewNeutralIsPhysical = false
        lastPreviewDynBl = null
        lastAeHasTelemetry = false
        lastAePostRawBoost = 100
        try { locationCancelSignal?.cancel() } catch (_: Exception) {}
        locationCancelSignal = null
        cameraSessionOpenedMs = 0L
        subPreviewDisabledByFallback = false
        hasPendingManualShutter = false
        onDemandCaptureWaiting.set(false)
        zslFallbackDisabled = false
        hdrBurstTimeoutRunnable?.let { cameraHandler?.removeCallbacks(it) }
        hdrBurstTimeoutRunnable = null
        var pendingHdrCb: ((Map<String, Any?>?, String?) -> Unit)? = null
        synchronized(hdrBurstLock) {
            hdrBurstWaiting.set(false)
            hdrBurstExpected = 0
            hdrBurstBaseFrames.clear()
            hdrBurstTargetTimestamps.clear()
            hdrBurstImagesByTs.clear()
            hdrBurstResultsByTs.clear()
            hdrBurstIsJpeg = false
            hdrBurstJpegByTs.clear()
            hdrBurstEarlyJpegs.clear()
            hdrBurstPlannedExpByTs.clear()
            hdrBurstPlannedExpList = emptyList()
            hdrBurstEarlyImages.clear()
            hdrBurstCustomFinishHook = null
            pendingHdrCb = hdrBurstCallback
            hdrBurstCallback = null
        }
        var pendingStillCbToCancel: ((Map<String, Any?>?, String?) -> Unit)? = null
        synchronized(captureLock) {
            try { pendingStillImage?.close() } catch (_: Exception) {}
            pendingStillImage = null
            pendingStillResult = null
            pendingStillCbToCancel = pendingStillCallback
            pendingStillCallback = null
        }
        capturingNow.set(false)
        clearZslRing()
        pendingHdrCb?.let { cb ->
            try { cb.invoke(null, "Camera closed") } catch (_: Exception) {}
        }
        pendingStillCbToCancel?.let { cb ->
            try { cb.invoke(null, "Camera closed") } catch (_: Exception) {}
        }
        lastPreviewFrameNano = 0L
        emaPreviewFrameDeltaMs = 0.0
        previewFrameCount = 0L
        previewBoundToPhysical = false
        lastPreviewSnapshot.set(null)
        try { captureSession?.close() } catch (_: Exception) {}
        captureSession = null
        try { cameraDevice?.close() } catch (_: Exception) {}
        cameraDevice = null
        try { closeStillReaderSafely(stillReader) } catch (_: Exception) {}
        stillReader = null
        try { subPreviewReader?.close() } catch (_: Exception) {}
        subPreviewReader = null
        try { previewSurface?.release() } catch (_: Exception) {}
        previewSurface = null
        if (releaseTexture) {
            val toRelease = textureEntry
            textureEntry = null
            if (toRelease != null) {
                activity.runOnUiThread {
                    try { toRelease.release() } catch (_: Exception) {}
                }
            }
        }
        latestSubFrame.set(null)
        return hadActiveCamera
    }

    fun dispose() {
        openGeneration.incrementAndGet()
        activity.runOnUiThread { stopOrientationListenerOnUi() }
        if (torchCallbackRegistered) {
            try { cameraManager.unregisterTorchCallback(torchCallback) } catch (_: Exception) {}
            torchCallbackRegistered = false
        }
        val handler = cameraHandler
        if (handler != null) {
            handler.post { closeCameraInternal(releaseTexture = true) }
        } else {
            val toRelease = textureEntry
            textureEntry = null
            activity.runOnUiThread {
                try { toRelease?.release() } catch (_: Exception) {}
            }
        }
        try { cameraThread?.quitSafely() } catch (_: Exception) {}
        cameraThread = null
        try { subPreviewThread?.quitSafely() } catch (_: Exception) {}
        subPreviewThread = null
        subPreviewHandler = null
        cameraHandler = null
        ioExecutor.shutdown()
    }

    /**
     * Captures a full real-device diagnostic snapshot (logical/physical CameraCharacteristics,
     * live preview CaptureResult vs STILL_CAPTURE CaptureResult, DNG IFD0 tags, and RAW vs YUV
     * center RGB & luminance percentile stats) to debug WB and contrast/dynamic-range parity.
     */
    private fun updatePreviewTonemapInverseLut(curve: android.hardware.camera2.params.TonemapCurve?) {
        if (curve == null) {
            lastPreviewTonemapRemapU8 = null
            lastPreviewTonemapLinLut = null
            lastPreviewTonemapPoints = 0
            return
        }
        val n = curve.getPointCount(android.hardware.camera2.params.TonemapCurve.CHANNEL_GREEN)
        if (n < 2) {
            lastPreviewTonemapRemapU8 = null
            lastPreviewTonemapLinLut = null
            lastPreviewTonemapPoints = 0
            return
        }
        val xs = DoubleArray(n)
        val ys = DoubleArray(n)
        for (i in 0 until n) {
            val pt = curve.getPoint(android.hardware.camera2.params.TonemapCurve.CHANNEL_GREEN, i)
            xs[i] = pt.x.toDouble().coerceIn(0.0, 1.0)
            ys[i] = pt.y.toDouble().coerceIn(0.0, 1.0)
            if (i > 0 && (xs[i] < xs[i - 1] - 1e-4 || ys[i] < ys[i - 1] - 1e-4)) {
                lastPreviewTonemapRemapU8 = null
                lastPreviewTonemapLinLut = null
                lastPreviewTonemapPoints = 0
                return
            }
        }
        if (ys[0] > 0.08 || ys[n - 1] < 0.92) {
            lastPreviewTonemapRemapU8 = null
            lastPreviewTonemapLinLut = null
            lastPreviewTonemapPoints = 0
            return
        }
        val linLut = DoubleArray(256)
        val remapU8 = ByteArray(256)
        var seg = 0
        for (i in 0 until 256) {
            val outVal = i / 255.0
            while (seg < n - 2 && ys[seg + 1] < outVal) {
                seg++
            }
            val y0 = ys[seg]; val y1 = ys[seg + 1]
            val x0 = xs[seg]; val x1 = xs[seg + 1]
            val lin = if (y1 > y0 + 1e-6) {
                val t = ((outVal - y0) / (y1 - y0)).coerceIn(0.0, 1.0)
                (x0 + t * (x1 - x0)).coerceIn(0.0, 1.0)
            } else {
                x0.coerceIn(0.0, 1.0)
            }
            linLut[i] = lin
            val srgb = if (lin <= 0.0031308) {
                12.92 * lin
            } else {
                1.055 * lin.pow(1.0 / 2.4) - 0.055
            }
            remapU8[i] = (srgb.coerceIn(0.0, 1.0) * 255.0).roundToInt().coerceIn(0, 255).toByte()
        }
        lastPreviewTonemapLinLut = linLut
        lastPreviewTonemapRemapU8 = remapU8
        lastPreviewTonemapPoints = n
    }

    fun saveDiagnosticsReport(report: String, fileName: String?, result: MethodChannel.Result) {
        ioExecutor.execute {
            val safeName = (fileName?.takeIf { it.isNotBlank() }
                ?: "pm_camera_debug_${SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(Date())}.txt")
            val reportBytes = report.toByteArray(Charsets.UTF_8)
            try {
                var savedLocation: String
                try {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        val values = ContentValues().apply {
                            put(MediaStore.Downloads.DISPLAY_NAME, safeName)
                            put(MediaStore.Downloads.MIME_TYPE, "text/plain")
                            put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/PhotonMeteor")
                            put(MediaStore.Downloads.IS_PENDING, 1)
                        }
                        val resolver = activity.contentResolver
                        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                            ?: throw IllegalStateException("MediaStore.Downloads insert returned null")
                        try {
                            resolver.openOutputStream(uri)?.use { os ->
                                os.write(reportBytes)
                                os.flush()
                            } ?: throw IllegalStateException("openOutputStream returned null")
                            values.clear()
                            values.put(MediaStore.Downloads.IS_PENDING, 0)
                            resolver.update(uri, values, null, null)
                        } catch (t: Throwable) {
                            try { resolver.delete(uri, null, null) } catch (_: Exception) {}
                            throw t
                        }
                        savedLocation = "Downloads/PhotonMeteor/$safeName"
                    } else {
                        val dlDir = File(
                            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                            "PhotonMeteor",
                        )
                        dlDir.mkdirs()
                        val outFile = File(dlDir, safeName)
                        outFile.writeBytes(reportBytes)
                        savedLocation = outFile.absolutePath
                    }
                } catch (_: Throwable) {
                    val tmpTxt = File(activity.cacheDir, safeName)
                    tmpTxt.writeBytes(reportBytes)
                    saveCaptureToPicturesPhotonMeteor(tmpTxt, safeName, "text/plain")
                    tmpTxt.delete()
                    savedLocation = "PMCamera/$safeName"
                }
                activity.runOnUiThread {
                    result.success(
                        mapOf(
                            "ok" to true,
                            "fileName" to safeName,
                            "location" to savedLocation,
                            "bytes" to reportBytes.size,
                        )
                    )
                }
            } catch (e: Throwable) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to (e.message ?: e.toString())))
                }
            }
        }
    }

    /**
     * Round 110: Packages calibration report + structured HDR diagnostics JSON + raw burst frames
     * (0-EV DNG + .pmraw sidecars + merged probe DNG) into a single ZIP saved in Downloads/PhotonMeteor.
     */
    fun saveDebugBundleZip(
        filePaths: List<String>,
        reportText: String,
        diagJson: String,
        fileName: String?,
        result: MethodChannel.Result,
    ) {
        ioExecutor.execute {
            val safeName = (fileName?.takeIf { it.isNotBlank() }
                ?: "pm_hdr_debug_${SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(Date())}.zip")
            val tmpZip = File(activity.cacheDir, safeName)
            try {
                var addedFiles = 0
                java.util.zip.ZipOutputStream(java.io.BufferedOutputStream(java.io.FileOutputStream(tmpZip))).use { zos ->
                    fun addTextEntry(name: String, text: String) {
                        zos.putNextEntry(java.util.zip.ZipEntry(name))
                        zos.write(text.toByteArray(Charsets.UTF_8))
                        zos.closeEntry()
                        addedFiles++
                    }
                    if (reportText.isNotEmpty()) {
                        addTextEntry("calibration_report.txt", reportText)
                    }
                    if (diagJson.isNotEmpty()) {
                        addTextEntry("hdr_diag.json", diagJson)
                    }
                    val buf = ByteArray(65536)
                    val usedNames = HashSet<String>()
                    for (path in filePaths) {
                        val f = File(path)
                        if (!f.exists() || !f.isFile) continue
                        var entryName = f.name
                        if (!usedNames.add(entryName)) {
                            entryName = "${addedFiles}_$entryName"
                        }
                        zos.putNextEntry(java.util.zip.ZipEntry(entryName))
                        java.io.FileInputStream(f).use { fis ->
                            while (true) {
                                val n = fis.read(buf)
                                if (n <= 0) break
                                zos.write(buf, 0, n)
                            }
                        }
                        zos.closeEntry()
                        addedFiles++
                    }
                }
                val zipBytes = tmpZip.length()
                val savedLocation: String
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    val values = ContentValues().apply {
                        put(MediaStore.Downloads.DISPLAY_NAME, safeName)
                        put(MediaStore.Downloads.MIME_TYPE, "application/zip")
                        put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/PhotonMeteor")
                        put(MediaStore.Downloads.IS_PENDING, 1)
                    }
                    val resolver = activity.contentResolver
                    val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                        ?: throw IllegalStateException("MediaStore.Downloads insert returned null")
                    try {
                        resolver.openOutputStream(uri)?.use { out ->
                            tmpZip.inputStream().use { inp -> inp.copyTo(out) }
                        } ?: throw IllegalStateException("Failed to open Downloads output stream")
                        val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
                        resolver.update(uri, done, null, null)
                        savedLocation = "Downloads/PhotonMeteor/$safeName"
                    } catch (e: Throwable) {
                        try { resolver.delete(uri, null, null) } catch (_: Throwable) {}
                        throw e
                    }
                } else {
                    @Suppress("DEPRECATION")
                    val dir = File(
                        Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                        "PhotonMeteor",
                    ).apply { mkdirs() }
                    val dst = File(dir, safeName)
                    tmpZip.copyTo(dst, overwrite = true)
                    savedLocation = dst.absolutePath
                }
                tmpZip.delete()
                activity.runOnUiThread {
                    result.success(
                        mapOf(
                            "ok" to true,
                            "fileName" to safeName,
                            "location" to savedLocation,
                            "bytes" to zipBytes,
                            "fileCount" to addedFiles,
                        ),
                    )
                }
            } catch (e: Throwable) {
                try { tmpZip.delete() } catch (_: Throwable) {}
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to (e.message ?: e.toString())))
                }
            }
        }
    }

    private fun extractLinearSrgbCcm(
        previewRes: CaptureResult?,
        stillRes: CaptureResult?,
        chars: CameraCharacteristics,
    ): Pair<DoubleArray?, String> {
        fun readTransform(t: android.hardware.camera2.params.ColorSpaceTransform?): DoubleArray? {
            if (t == null) return null
            val m = DoubleArray(9)
            var isIdentity = true
            for (r in 0 until 3) {
                for (c in 0 until 3) {
                    val rat = t.getElement(c, r)
                    if (rat.denominator == 0) return null
                    val v = rat.toDouble()
                    if (!v.isFinite()) return null
                    m[r * 3 + c] = v
                    val exp = if (r == c) 1.0 else 0.0
                    if (abs(v - exp) > 1e-3) isIdentity = false
                }
            }
            return if (isIdentity) null else m
        }

        readTransform(previewRes?.get(CaptureResult.COLOR_CORRECTION_TRANSFORM))?.let {
            return Pair(it, "previewCCM")
        }
        readTransform(stillRes?.get(CaptureResult.COLOR_CORRECTION_TRANSFORM))?.let {
            return Pair(it, "stillCCM")
        }
        val fm = readTransform(chars.get(CameraCharacteristics.SENSOR_FORWARD_MATRIX1))
        if (fm != null) {
            // Standard Bradford-adapted XYZ D50 -> linear sRGB
            val xyzToSrgb = doubleArrayOf(
                3.1338561, -1.6168667, -0.4906146,
                -0.9787684, 1.9161415, 0.0334540,
                0.0719453, -0.2289914, 1.4052427,
            )
            val m = DoubleArray(9)
            for (r in 0 until 3) {
                for (c in 0 until 3) {
                    m[r * 3 + c] =
                        xyzToSrgb[r * 3 + 0] * fm[0 * 3 + c] +
                        xyzToSrgb[r * 3 + 1] * fm[1 * 3 + c] +
                        xyzToSrgb[r * 3 + 2] * fm[2 * 3 + c]
                }
                val rowSum = m[r * 3 + 0] + m[r * 3 + 1] + m[r * 3 + 2]
                if (abs(rowSum) > 1e-3) {
                    m[r * 3 + 0] /= rowSum
                    m[r * 3 + 1] /= rowSum
                    m[r * 3 + 2] /= rowSum
                }
            }
            return Pair(m, "FM1->sRGB")
        }
        return Pair(null, "none")
    }

    /**
     * Computes center 50% RAW percentiles and same-space (CCM -> linear sRGB) midtone WB ratios.
     * Returns 8-element DoubleArray:
     * [0]=P10, [1]=P50, [2]=P90 (boost-adjusted G norm),
     * [3]=srgbR/G, [4]=srgbB/G,
     * [5]=camWbR/G, [6]=camWbB/G,
     * [7]=midtoneValidRatio (0..1)
     */
    private fun computeRawCenterPercentiles(
        image: Image,
        chars: CameraCharacteristics,
        res: CaptureResult,
        ccm: DoubleArray? = null,
    ): DoubleArray? {
        if (image.format != ImageFormat.RAW_SENSOR) return null
        val w = image.width
        val h = image.height
        val cfa = chars.get(CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT)
            ?: CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_RGGB
        val dynBl = res.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
        val staticBl = chars.get(CameraCharacteristics.SENSOR_BLACK_LEVEL_PATTERN)
        val bl = DoubleArray(4) { i ->
            when {
                dynBl != null && dynBl.size >= 4 -> dynBl[i].toDouble()
                staticBl != null -> staticBl.getOffsetForIndex(i % 2, i / 2).toDouble()
                else -> 0.0
            }
        }
        val wl = (chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL) ?: 1023).toDouble().coerceAtLeast(64.0)
        val boostScale = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            ((res.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: 100).toDouble() / 100.0).coerceIn(0.5, 16.0)
        } else 1.0
        val plane = image.planes[0]
        val buf = plane.buffer.duplicate().order(ByteOrder.LITTLE_ENDIAN)
        val rowStride = plane.rowStride
        val x0 = ((w / 4) and 1.inv()).coerceAtLeast(0)
        val x1 = (((w * 3) / 4) and 1.inv()).coerceAtMost(w - 2)
        val y0 = ((h / 4) and 1.inv()).coerceAtLeast(0)
        val y1 = (((h * 3) / 4) and 1.inv()).coerceAtMost(h - 2)
        val step = (max(2, min(x1 - x0, y1 - y0) / 48) and 1.inv()).coerceAtLeast(2)
        val gNorms = ArrayList<Double>(2500)
        var srAll = 0.0; var sgAll = 0.0; var sbAll = 0.0; var cntAll = 0
        var srMid = 0.0; var sgMid = 0.0; var sbMid = 0.0; var cntMid = 0
        val denomR = max(1.0, wl - bl[0])
        val denomG = max(1.0, wl - bl[1])
        val denomB = max(1.0, wl - bl[3])
        var y = y0
        while (y < y1) {
            val r0 = y * rowStride; val r1 = (y + 1) * rowStride
            var x = x0
            while (x < x1) {
                val v00 = max(0.0, (buf.getShort(r0 + x * 2).toInt() and 0xFFFF) - bl[0])
                val v01 = max(0.0, (buf.getShort(r0 + (x + 1) * 2).toInt() and 0xFFFF) - bl[1])
                val v10 = max(0.0, (buf.getShort(r1 + x * 2).toInt() and 0xFFFF) - bl[2])
                val v11 = max(0.0, (buf.getShort(r1 + (x + 1) * 2).toInt() and 0xFFFF) - bl[3])
                val r: Double; val g: Double; val b: Double
                when (cfa) {
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GRBG -> { g = 0.5 * (v00 + v11); r = v01; b = v10 }
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GBRG -> { g = 0.5 * (v00 + v11); b = v01; r = v10 }
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_BGGR -> { b = v00; g = 0.5 * (v01 + v10); r = v11 }
                    else -> { r = v00; g = 0.5 * (v01 + v10); b = v11 }
                }
                val rNorm = r / denomR
                val gNorm = g / denomG
                val bNorm = b / denomB
                srAll += r; sgAll += g; sbAll += b; cntAll++
                if (gNorm in 0.02..0.85 && rNorm < 0.90 && bNorm < 0.90) {
                    srMid += r; sgMid += g; sbMid += b; cntMid++
                }
                gNorms.add((gNorm * boostScale).coerceIn(1e-5, 1.0))
                x += step
            }
            y += step
        }
        if (cntAll == 0 || gNorms.size < 16) return null
        gNorms.sort()
        fun pct(p: Double) = gNorms[((gNorms.size - 1) * p).toInt().coerceIn(0, gNorms.size - 1)]
        val useMid = cntMid >= max(16, cntAll / 10)
        val sr = if (useMid) srMid else srAll
        val sg = if (useMid) sgMid else sgAll
        val sb = if (useMid) sbMid else sbAll
        val neutral = extractValidNeutral(res)
        val nR = neutral?.get(0) ?: 1.0
        val nB = neutral?.get(2) ?: 1.0
        val camWbR = (sr / max(sg, 1e-4)) / max(nR, 1e-4)
        val camWbB = (sb / max(sg, 1e-4)) / max(nB, 1e-4)
        val (srgbR, srgbB) = if (ccm != null) {
            val outR = (ccm[0] * camWbR + ccm[1] * 1.0 + ccm[2] * camWbB).coerceAtLeast(1e-4)
            val outG = (ccm[3] * camWbR + ccm[4] * 1.0 + ccm[5] * camWbB).coerceAtLeast(1e-4)
            val outB = (ccm[6] * camWbR + ccm[7] * 1.0 + ccm[8] * camWbB).coerceAtLeast(1e-4)
            Pair(outR / outG, outB / outG)
        } else {
            Pair(camWbR, camWbB)
        }
        val validRatio = cntMid.toDouble() / cntAll.toDouble()
        return doubleArrayOf(pct(0.10), pct(0.50), pct(0.90), srgbR, srgbB, camWbR, camWbB, validRatio)
    }

    /**
     * Computes center 50% Preview linear-sRGB percentiles and midtone-filtered R/G, B/G ratios.
     * Returns 6-element DoubleArray: [0]=P10, [1]=P50, [2]=P90, [3]=midR/G, [4]=midB/G, [5]=midValidRatio
     */
    private fun computePreviewCenterPercentiles(frame: SubPreviewFrame): DoubleArray? {
        val w = frame.width; val h = frame.height
        val x0 = w / 4; val x1 = (w * 3) / 4; val y0 = h / 4; val y1 = (h * 3) / 4
        var srAll = 0.0; var sgAll = 0.0; var sbAll = 0.0; var cntAll = 0
        var srMid = 0.0; var sgMid = 0.0; var sbMid = 0.0; var cntMid = 0
        val ys = ArrayList<Double>((x1 - x0) * (y1 - y0))
        for (y in y0 until y1) {
            val row = y * w
            for (x in x0 until x1) {
                val idx = (row + x) * 4
                val r = srgbToLinLut[frame.rgba[idx].toInt() and 0xFF]
                val g = srgbToLinLut[frame.rgba[idx + 1].toInt() and 0xFF]
                val b = srgbToLinLut[frame.rgba[idx + 2].toInt() and 0xFF]
                val lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).coerceIn(1e-5, 1.0)
                srAll += r; sgAll += g; sbAll += b; cntAll++
                if (lum in 0.02..0.85 && r < 0.92 && g < 0.92 && b < 0.92) {
                    srMid += r; sgMid += g; sbMid += b; cntMid++
                }
                ys.add(lum)
            }
        }
        if (cntAll == 0 || ys.size < 16) return null
        ys.sort()
        fun pct(p: Double) = ys[((ys.size - 1) * p).toInt().coerceIn(0, ys.size - 1)]
        val useMid = cntMid >= max(16, cntAll / 10)
        val sr = if (useMid) srMid else srAll
        val sg = if (useMid) sgMid else sgAll
        val sb = if (useMid) sbMid else sbAll
        val validRatio = cntMid.toDouble() / cntAll.toDouble()
        return doubleArrayOf(pct(0.10), pct(0.50), pct(0.90), sr / max(sg, 1e-4), sb / max(sg, 1e-4), validRatio)
    }

    /**
     * Computes safe same-space WB and residual tone biases with anti-magenta guardrails.
     */
    private fun solveSafeCalibrationBiases(
        prevPct: DoubleArray,
        rawPct: DoubleArray,
        hasCcm: Boolean,
        lowLightWarning: Boolean,
        isoClamped: Boolean,
        expEquivRatio: Double,
        tonemapInvConsistent: Boolean = true,
    ): DoubleArray {
        val eq = expEquivRatio.coerceIn(0.25, 4.0)
        val rawP10 = (rawPct[0] * eq).coerceIn(1e-5, 1.0)
        val rawP50 = (rawPct[1] * eq).coerceIn(1e-5, 1.0)
        val rawP90 = (rawPct[2] * eq).coerceIn(1e-5, 1.0)
        val prevP10 = prevPct[0]; val prevP50 = prevPct[1]; val prevP90 = prevPct[2]
        val overexposed = prevP50 > 0.60 || rawP50 > 0.60
        val underexposed = prevP50 < 0.03 || rawP50 < 0.02

        // 1. WB gains (only trust when compared in the SAME linear sRGB space via CCM/FM1)
        var wbR = 1.0
        var wbB = 1.0
        val midEnough = rawPct[7] >= 0.65 && prevPct[5] >= 0.65
        if (hasCcm && midEnough && !lowLightWarning && !overexposed && !underexposed && tonemapInvConsistent) {
            val rRatio = (prevPct[3] / rawPct[3].coerceAtLeast(1e-4)).coerceIn(0.85, 1.15)
            val bRatio = (prevPct[4] / rawPct[4].coerceAtLeast(1e-4)).coerceIn(0.85, 1.15)
            // Trust native DNG AsShotNeutral unless same-space discrepancy exceeds 6%
            if (abs(rRatio - 1.0) > 0.06) {
                wbR = (1.0 + (rRatio - 1.0) * 0.45).coerceIn(0.90, 1.12)
            }
            if (abs(bRatio - 1.0) > 0.06) {
                wbB = (1.0 + (bRatio - 1.0) * 0.45).coerceIn(0.90, 1.12)
            }
            // Anti-magenta guardrail: never boost BOTH R and B above G simultaneously
            if (wbR > 1.02 && wbB > 1.02) {
                val shift = min(wbR, wbB) - 1.0
                wbR = (wbR - shift).coerceIn(0.90, 1.12)
                wbB = (wbB - shift).coerceIn(0.90, 1.12)
            }
        }

        // 2. Residual exposure / highlights / shadows bias (conservative so it never double-counts matchRawToPreview)
        var evBias = 0.0
        var hiBias = 0.0
        var shBias = 0.0
        if (!lowLightWarning && !isoClamped && !overexposed && !underexposed && tonemapInvConsistent) {
            val rawEvDelta = (ln(prevP50 / rawP50.coerceAtLeast(1e-5)) / ln(2.0)).coerceIn(-1.0, 1.0)
            if (abs(rawEvDelta) > 0.30) {
                evBias = (rawEvDelta * 0.25).coerceIn(-0.45, 0.45)
            }
            val rawP10Ev = ln(rawP10 / 0.184) / ln(2.0) + rawEvDelta
            val prevP10Ev = ln(prevP10 / 0.184) / ln(2.0)
            val rawP90Ev = ln(rawP90 / 0.184) / ln(2.0) + rawEvDelta
            val prevP90Ev = ln(prevP90 / 0.184) / ln(2.0)

            val deltaSh = prevP10Ev - rawP10Ev
            if (abs(deltaSh) > 0.22) {
                val ps = max(-rawP10Ev + 0.25, 0.0)
                val qs = (ps * ps) / (ps + 0.30)
                if (qs > 0.10) {
                    val coef = if (deltaSh >= 0.0) 0.94 else 1.00
                    shBias = ((deltaSh / (coef * qs)) * 0.35).coerceIn(-0.30, 0.30)
                }
            }
            val deltaHi = prevP90Ev - rawP90Ev
            if (abs(deltaHi) > 0.22) {
                val ph = max(rawP90Ev + 0.25, 0.0)
                val qh = (ph * ph) / (ph + 0.30)
                if (qh > 0.10) {
                    val coef = if (deltaHi <= 0.0) 0.94 else 0.90
                    hiBias = ((-deltaHi / (coef * qh)) * 0.35).coerceIn(-0.30, 0.30)
                }
            }
        }
        return doubleArrayOf(wbR, wbB, evBias, hiBias, shBias)
    }

    fun calibrateCurrentLens(result: MethodChannel.Result) {
        ensureCameraThread()
        val handler = cameraHandler!!
        val waitStartMs = System.currentTimeMillis()
        fun executeCalib() {
            val device = cameraDevice
            val session = captureSession
            val stillRdr = stillReader
            val logicalChars = activeChars
            val stillChars = activeStillChars ?: logicalChars
            if (device == null || session == null || stillRdr == null || logicalChars == null || stillChars == null) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to "Camera is not open"))
                }
                return
            }
            val snapNow = lastPreviewSnapshot.get()
            val snapFresh = subPreviewDisabledByFallback ||
                (snapNow != null && snapNow.capturedMs >= cameraSessionOpenedMs)
            val prevResNow = lastPreviewCaptureResult
            val awbStateNow = prevResNow?.get(CaptureResult.CONTROL_AWB_STATE)
            val awbSettled = awbStateNow == CameraMetadata.CONTROL_AWB_STATE_CONVERGED ||
                awbStateNow == CameraMetadata.CONTROL_AWB_STATE_LOCKED
            val elapsedWait = System.currentTimeMillis() - waitStartMs
            if (((!snapFresh || prevResNow == null) && elapsedWait < 1100L) ||
                (!awbSettled && elapsedWait < 1300L)
            ) {
                handler.postDelayed({ executeCalib() }, 80L)
                return
            }
            if (!capturingNow.compareAndSet(false, true)) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to "Capture already in progress"))
                }
                return
            }
            captureStartedMs = System.currentTimeMillis()
            val previewSnap = lastPreviewSnapshot.get()
            val physId = activePhysicalCameraId
            val done = AtomicBoolean(false)
            val calibImage = AtomicReference<Image?>(null)
            val calibResult = AtomicReference<TotalCaptureResult?>(null)

            fun finishCalib(err: String?) {
                if (!done.compareAndSet(false, true)) return
                onDemandCaptureWaiting.set(false)
                stillRdr.setOnImageAvailableListener({ r ->
                    handleStillReaderImage(r)
                }, subPreviewHandler ?: handler)
                capturingNow.set(false)
                cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                val img = calibImage.getAndSet(null)
                val stillRes = calibResult.getAndSet(null)
                if (err != null || img == null || stillRes == null) {
                    try { img?.close() } catch (_: Exception) {}
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "error" to (err ?: "Missing calibration frame")))
                    }
                    return
                }
                try {
                    val rawPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        stillRes.physicalCameraTotalResults[physId]
                    } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        @Suppress("DEPRECATION")
                        stillRes.physicalCameraResults[physId]
                    } else null
                    val physNeutral = rawPhysRes?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
                    val physNeutralValid = physNeutral != null && physNeutral.size == 3 &&
                        physNeutral.all { it.denominator != 0 && it.toDouble() > 1e-4 && it.toDouble().isFinite() }
                    val physHasCoreExif = rawPhysRes != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_SENSITIVITY) != null &&
                        rawPhysRes.get(CaptureResult.LENS_FOCAL_LENGTH) != null &&
                        rawPhysRes.get(CaptureResult.LENS_APERTURE) != null
                    val dngResult: CaptureResult = if (rawPhysRes != null && physNeutralValid && physHasCoreExif) rawPhysRes else stillRes

                    val (ccm, _) = extractLinearSrgbCcm(lastPreviewCaptureResult, stillRes, stillChars)
                    val prevPct = previewSnap?.let { computePreviewCenterPercentiles(it) }
                    val rawPct = computeRawCenterPercentiles(img, stillChars, dngResult, ccm)
                    if (prevPct == null || rawPct == null) {
                        activity.runOnUiThread {
                            result.success(mapOf(
                                "ok" to false,
                                "error" to "Current lens does not support RAW + YUV comparison",
                            ))
                        }
                        return
                    }
                    val pIso = lastPreviewCaptureResult?.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
                    val sIso = dngResult.get(CaptureResult.SENSOR_SENSITIVITY) ?: stillRes.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
                    val pExp = lastPreviewCaptureResult?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                    val sExp = dngResult.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: stillRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                    val expEq = if (pIso > 0 && sIso > 0 && pExp > 0L && sExp > 0L) {
                        (pExp.toDouble() * pIso.toDouble()) / (sExp.toDouble() * sIso.toDouble())
                    } else 1.0
                    val lowLight = prevPct[1] < 0.02 || rawPct[1] < 0.012
                    val isoClamp = pIso > 0 && sIso > 0 && sIso < (pIso * 0.85).toInt()
                    val biases = solveSafeCalibrationBiases(prevPct, rawPct, ccm != null, lowLight, isoClamp, expEq)

                    activity.runOnUiThread {
                        result.success(mapOf(
                            "ok" to true,
                            "wbGainR" to biases[0],
                            "wbGainB" to biases[1],
                            "exposureBiasEv" to biases[2],
                            "highlightsBias" to biases[3],
                            "shadowsBias" to biases[4],
                        ))
                    }
                } catch (e: Throwable) {
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "error" to (e.message ?: e.toString())))
                    }
                } finally {
                    try { img.close() } catch (_: Exception) {}
                }
            }

            fun tryCompleteCalib() {
                if (calibImage.get() != null && calibResult.get() != null) {
                    finishCalib(null)
                }
            }

            val watchdog = Runnable { finishCalib("Calibration capture timed out") }
            handler.postDelayed(watchdog, 4500L)

            stillRdr.setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                if (done.get()) {
                    img.close()
                    return@setOnImageAvailableListener
                }
                calibImage.getAndSet(img)?.close()
                if (calibResult.get() != null) {
                    handler.removeCallbacks(watchdog)
                    tryCompleteCalib()
                }
            }, handler)

            try {
                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                req.addTarget(stillRdr.surface)
                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
                session.capture(req.build(), object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, cr: TotalCaptureResult) {
                        calibResult.set(cr)
                        if (calibImage.get() != null) {
                            handler.removeCallbacks(watchdog)
                            tryCompleteCalib()
                        }
                    }
                    override fun onCaptureFailed(s: CameraCaptureSession, r: CaptureRequest, f: android.hardware.camera2.CaptureFailure) {
                        handler.removeCallbacks(watchdog)
                        finishCalib("CaptureFailed reason=${f.reason}")
                    }
                }, handler)
            } catch (e: Throwable) {
                handler.removeCallbacks(watchdog)
                finishCalib(e.message ?: e.toString())
            }
        }
        handler.post { executeCalib() }
    }

    fun runCameraDiagnostics(slotLabel: String?, skipSave: Boolean, result: MethodChannel.Result) {
        ensureCameraThread()
        val handler = cameraHandler!!
        val waitStartMs = System.currentTimeMillis()
        fun executeDiag() {
            val device = cameraDevice
            val session = captureSession
            val stillRdr = stillReader
            val logicalChars = activeChars
            val stillChars = activeStillChars ?: logicalChars
            if (device == null || session == null || stillRdr == null || logicalChars == null || stillChars == null) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to "Camera is not open"))
                }
                return
            }
            // Wait briefly for a fresh preview frame & CaptureResult from the current lens session
            val snapNow = lastPreviewSnapshot.get()
            val snapFresh = subPreviewDisabledByFallback ||
                (snapNow != null && snapNow.capturedMs >= cameraSessionOpenedMs)
            val prevResNow = lastPreviewCaptureResult
            val awbStateNow = prevResNow?.get(CaptureResult.CONTROL_AWB_STATE)
            val awbSettled = awbStateNow == CameraMetadata.CONTROL_AWB_STATE_CONVERGED ||
                awbStateNow == CameraMetadata.CONTROL_AWB_STATE_LOCKED
            val elapsedWait = System.currentTimeMillis() - waitStartMs
            if (((!snapFresh || prevResNow == null) && elapsedWait < 1100L) ||
                (!awbSettled && elapsedWait < 1300L)
            ) {
                handler.postDelayed({ executeDiag() }, 80L)
                return
            }
            if (!capturingNow.compareAndSet(false, true)) {
                activity.runOnUiThread {
                    result.success(mapOf("ok" to false, "error" to "Capture already in progress"))
                }
                return
            }
            captureStartedMs = System.currentTimeMillis()
            val previewSnap = lastPreviewSnapshot.get()
            val previewRes = lastPreviewCaptureResult
            val physId = activePhysicalCameraId
            val focals = stillChars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                ?.joinToString(",") { String.format(Locale.US, "%.2fmm", it) } ?: "none"
            val activeArr = stillChars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            val activeArrStr = if (activeArr != null) "${activeArr.width()}x${activeArr.height()}" else "none"

            val sb = StringBuilder()
            sb.appendLine("=== Photon Meteor Camera Diagnostics ===")
            if (!slotLabel.isNullOrBlank()) {
                sb.appendLine("SlotLabel: $slotLabel")
            }
            sb.appendLine("Device: ${Build.MANUFACTURER} ${Build.MODEL} (SDK ${Build.VERSION.SDK_INT})")
            sb.appendLine("ActiveLensId: $activeLensId | OpenCamId: $activeOpenCameraId | PhysicalId: ${physId ?: "none"} | ZoomOverride: ${activeZoomRatio ?: "none"} | SupportsRaw: $activeSupportsRaw")
            val diagFlashSrc = resolveFlashSource(logicalChars, activeOpenCameraId, activeLensId, activeLensFacing)
            val diagNativeFlash = logicalChars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
            sb.appendLine("Focal: $focals | ActiveArray: $activeArrStr | PreviewSize: ${previewSize.width}x${previewSize.height} | SensorOrient: $sensorOrientation | DevRot: $deviceRotationDeg | CaptureOrientDeg: ${computeCaptureOrientationDeg()}")
            sb.appendLine(String.format(Locale.US, "OrientSensor: %s | Gravity: (%.2f, %.2f, %.2f) | RawDeg: %d", orientationSensorTypeName, lastGravityX, lastGravityY, lastGravityZ, lastRawOrientationDeg))
            sb.appendLine("Flash: source=${diagFlashSrc.wire} | nativeHw=$diagNativeFlash | auxCamId=${auxFlashCameraId ?: "none"} | auxUnavailable=$auxTorchUnavailable")
            sb.appendLine("TonemapInvActive: ${lastPreviewTonemapRemapU8 != null} (pts=$lastPreviewTonemapPoints) | PreviewBoundToPhys: $previewBoundToPhysical | SubPreviewFallback: $subPreviewDisabledByFallback")
            if (previewSnap != null) {
                sb.appendLine("YUVLayout: ${previewSnap.yuvLayoutInfo} | PreviewAgeMs: ${captureStartedMs - previewSnap.capturedMs}")
            }
            sb.appendLine()
            sb.appendLine("--- Pipeline, Sensor & ZSL Capabilities ---")
            val hwLevel = when (logicalChars.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)) {
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY -> "LEGACY"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED -> "LIMITED"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_FULL -> "FULL"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_3 -> "LEVEL_3"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_EXTERNAL -> "EXTERNAL"
                else -> "UNKNOWN"
            }
            val pipeDepth = logicalChars.get(CameraCharacteristics.REQUEST_PIPELINE_MAX_DEPTH)
            val caps = logicalChars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
            val capNames = mutableListOf<String>()
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_RAW)) capNames.add("RAW")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)) capNames.add("MANUAL_SENSOR")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_PRIVATE_REPROCESSING)) capNames.add("PRIVATE_REPROC")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_YUV_REPROCESSING)) capNames.add("YUV_REPROC")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_BURST_CAPTURE)) capNames.add("BURST")
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)) capNames.add("LOGICAL_MULTI_CAM")
            val isoRangeDiag = stillChars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            val boostRangeDiag = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stillChars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
            } else null
            val logExpRange = logicalChars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
            val physExpRange = if (stillChars !== logicalChars) stillChars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE) else null
            val (effMinNs, effMaxNs) = resolveEffectiveExposureRange()
            val stillMapDiag = stillChars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val rawOutSizes = stillMapDiag?.getOutputSizes(ImageFormat.RAW_SENSOR)
            val rawActiveArrDiag = stillChars.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE)
                ?: stillChars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            val selRawSize = rawOutSizes?.let { chooseHardwareBinnedStillSize(it, rawActiveArrDiag, preferActiveMatch = true) }
            val rawMinDurMs = selRawSize?.let { (stillMapDiag.getOutputMinFrameDuration(ImageFormat.RAW_SENSOR, it) / 1e6) }
            val rawStallDurMs = selRawSize?.let { (stillMapDiag.getOutputStallDuration(ImageFormat.RAW_SENSOR, it) / 1e6) }
            val fpsRangesStrHdr = logicalChars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?.joinToString(",") { "[${it.lower},${it.upper}]" } ?: "none"
            val zslBufCounts = synchronized(zslLock) { Pair(zslImages.size, zslResults.size) }
            val measuredFps = if (emaPreviewFrameDeltaMs > 0.1) 1000.0 / emaPreviewFrameDeltaMs else 0.0
            val lscPresent = previewRes?.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) != null
            sb.appendLine("  HWLevel=$hwLevel | PipelineMaxDepth=$pipeDepth | Caps=[${capNames.joinToString(",")}]")
            sb.appendLine("  IsoRange=${isoRangeDiag?.let { "${it.lower}..${it.upper}" } ?: "none"} | PostRawBoostRange=${boostRangeDiag?.let { "${it.lower}..${it.upper}" } ?: "none"}")
            sb.appendLine("  ExpRange: logical=${logExpRange?.let { String.format(Locale.US, "%.3f..%.1fms", it.lower / 1e6, it.upper / 1e6) } ?: "none"} | physical=${physExpRange?.let { String.format(Locale.US, "%.3f..%.1fms", it.lower / 1e6, it.upper / 1e6) } ?: "same"} | effective=${String.format(Locale.US, "%.3f..%.1fms", effMinNs / 1e6, effMaxNs / 1e6)}")
            sb.appendLine("  FpsRanges: $fpsRangesStrHdr")
            val allRawStr = rawOutSizes?.joinToString(",") { "${it.width}x${it.height}" } ?: "none"
            sb.appendLine("  SelectedRawSize=${selRawSize?.let { "${it.width}x${it.height}" } ?: "none"} | AllRawSizes=[$allRawStr] | RawMinFrameDur=${rawMinDurMs?.let { String.format(Locale.US, "%.1fms", it) } ?: "n/a"} | RawStallDur=${rawStallDurMs?.let { String.format(Locale.US, "%.1fms", it) } ?: "n/a"}")
            if (lastRawBufferDiag != "none") {
                sb.appendLine("  ZslRawBufferDiag: $lastRawBufferDiag")
            }
            sb.appendLine("  ZslRingActive=${isZslRingActive()} | ZslFallbackDisabled=$zslFallbackDisabled | ZslRingImages=${zslBufCounts.first} | ZslRingResults=${zslBufCounts.second} | PreviewLscMap=$lscPresent")
            sb.appendLine("  PreviewMeasuredFps=${String.format(Locale.US, "%.1ffps", measuredFps)} (emaDelta=${String.format(Locale.US, "%.1fms", emaPreviewFrameDeltaMs)}, frames=$previewFrameCount) | AeState=${previewRes?.get(CaptureResult.CONTROL_AE_STATE)} | AfState=${previewRes?.get(CaptureResult.CONTROL_AF_STATE)} | AwbState=${previewRes?.get(CaptureResult.CONTROL_AWB_STATE)}")
            // Probe 1: Measure Scheme B ZSL Ring Buffer grab + DNG write latency before on-demand probe
            if (isZslRingActive()) {
                val tZslStartNs = System.nanoTime()
                val zslMatched = popMatchedZslFrame()
                val tZslGrabNs = System.nanoTime()
                sb.appendLine("--- ZSL Ring Buffer Probe (Scheme B Live Shutter Path) ---")
                if (zslMatched != null) {
                    val (zImg, zRes, zAgeMs) = zslMatched
                    val tmpZsl = File(activity.cacheDir, "pm_diag_zsl_${System.currentTimeMillis()}.dng")
                    try {
                        val tZDngStart = System.nanoTime()
                        val zPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                            zRes.physicalCameraTotalResults[physId]
                        } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                            @Suppress("DEPRECATION")
                            zRes.physicalCameraResults[physId]
                        } else null
                        val zDngRes: CaptureResult = zPhysRes ?: zRes
                        val zdng = DngCreator(stillChars, zDngRes)
                        zdng.setOrientation(sensorOrientToExif(computeCaptureOrientationDeg()))
                        zdng.setDescription("Photon Meteor RAW")
                        FileOutputStream(tmpZsl).use { fos -> zdng.writeByteBuffer(fos, Size(zImg.width, zImg.height), ByteBuffer.wrap(zImg.bytes).order(ByteOrder.nativeOrder()), 0L) }
                        zdng.close()
                        val tZDngDone = System.nanoTime()
                        try {
                            ensureDngExifMetadataInPlace(tmpZsl, stillChars, zDngRes, zRes)
                        } catch (_: Exception) {}
                        val tZExifDone = System.nanoTime()
                        val zExp = zDngRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: zRes.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        val zIso = zDngRes.get(CaptureResult.SENSOR_SENSITIVITY) ?: zRes.get(CaptureResult.SENSOR_SENSITIVITY)
                        val zBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                            zDngRes.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: zRes.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                        } else null
                        sb.appendLine("  ZSL_HIT=true | T_zslGrab (True Shutter Lag): ${String.format(Locale.US, "%.2fms", (tZslGrabNs - tZslStartNs) / 1e6)} | FrameAge: ${zAgeMs}ms")
                        sb.appendLine("  T_zslDngWrite: ${String.format(Locale.US, "%.1fms", (tZDngDone - tZDngStart) / 1e6)} | T_zslExifPatch: ${String.format(Locale.US, "%.1fms", (tZExifDone - tZDngDone) / 1e6)} | DngBytes: ${tmpZsl.length()}")
                        sb.appendLine("  ZSL ExpNs=$zExp ISO=$zIso Boost=$zBoost | TotalZslNative: ${String.format(Locale.US, "%.1fms", (tZExifDone - tZslStartNs) / 1e6)}")
                    } catch (e: Throwable) {
                        sb.appendLine("  ZSL_HIT=true | ZSL_DNG_ERROR=${e.message}")
                    } finally {

                        try { tmpZsl.delete() } catch (_: Exception) {}
                    }
                } else {
                    sb.appendLine("  ZSL_HIT=false (ring empty; images=${zslBufCounts.first}, results=${zslBufCounts.second})")
                }
            }
            sb.appendLine("--- Logical CameraCharacteristics ---")
            appendCharacteristicsDiag(sb, logicalChars)
            if (stillChars !== logicalChars) {
                sb.appendLine("--- Physical CameraCharacteristics ($physId) ---")
                appendCharacteristicsDiag(sb, stillChars)
            }
            sb.appendLine("--- Live Preview CaptureResult ---")
            appendCaptureResultDiag(sb, previewRes, physId)

            val done = AtomicBoolean(false)
            val diagImage = AtomicReference<Image?>(null)
            val diagResult = AtomicReference<TotalCaptureResult?>(null)
            val tDiagStartNs = System.nanoTime()
            val tSubmitNs = java.util.concurrent.atomic.AtomicLong(0L)
            val tCaptureStartedNs = java.util.concurrent.atomic.AtomicLong(0L)
            val tResultDoneNs = java.util.concurrent.atomic.AtomicLong(0L)
            val tImageAvailNs = java.util.concurrent.atomic.AtomicLong(0L)

            fun finishDiag(err: String?) {
                if (!done.compareAndSet(false, true)) return
                stillRdr.setOnImageAvailableListener({ r ->
                    val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                    onStillImageAvailable(img)
                }, handler)
                capturingNow.set(false)
                cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }
                if (err != null) {
                    diagImage.getAndSet(null)?.close()
                    sb.appendLine("DIAG_ERROR: $err")
                    val reportStr = sb.toString()
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "error" to err, "report" to reportStr))
                    }
                    return
                }
                val img = diagImage.getAndSet(null)
                val stillRes = diagResult.getAndSet(null)
                if (img == null || stillRes == null) {
                    img?.close()
                    activity.runOnUiThread {
                        result.success(mapOf("ok" to false, "error" to "Missing image or result", "report" to sb.toString()))
                    }
                    return
                }
                try {
                    sb.appendLine("--- Still CaptureResult ---")
                    appendCaptureResultDiag(sb, stillRes, physId)

                    val rawPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        stillRes.physicalCameraTotalResults[physId]
                    } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        @Suppress("DEPRECATION")
                        stillRes.physicalCameraResults[physId]
                    } else null
                    val physNeutral = rawPhysRes?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
                    val physNeutralValid = physNeutral != null && physNeutral.size == 3 &&
                        physNeutral.all { it.denominator != 0 && it.toDouble() > 1e-4 && it.toDouble().isFinite() }
                    val dngResult: CaptureResult = if (rawPhysRes != null && physNeutralValid) rawPhysRes else stillRes
                    sb.appendLine("DngCreator result source: ${if (dngResult === rawPhysRes) "physical($physId)" else "logical"}")

                    if (img.format == ImageFormat.RAW_SENSOR) {
                        sb.appendLine("--- Center 50% RAW Bayer Stats ---")
                        appendRawCenterStats(sb, img, stillChars, dngResult)

                        val tmpDng = File(activity.cacheDir, "pm_diag_${System.currentTimeMillis()}.dng")
                        try {
                            val tDngStartNs = System.nanoTime()
                            val diagLoc = getLastKnownLocationSafe()
                            val dng = DngCreator(stillChars, dngResult)
                            dng.setOrientation(sensorOrientToExif(computeCaptureOrientationDeg()))
                            dng.setDescription("Photon Meteor RAW")
                            diagLoc?.let { dng.setLocation(it) }
                            FileOutputStream(tmpDng).use { fos -> dng.writeImage(fos, img) }
                            dng.close()
                            val tDngWriteDoneNs = System.nanoTime()
                            try {
                                ensureDngExifMetadataInPlace(
                                    dngFile = tmpDng,
                                    chars = stillChars,
                                    primaryResult = dngResult,
                                    fallbackResult = stillRes,
                                )
                            } catch (_: Exception) {}
                            val tExifDoneNs = System.nanoTime()
                            val tReadyNs = max(tResultDoneNs.get(), tImageAvailNs.get())
                            fun msDiff(a: Long, b: Long): String =
                                if (a > 0L && b > 0L) String.format(Locale.US, "%.1fms", (b - a) / 1_000_000.0) else "n/a"
                            val fpsRangesStr = logicalChars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                                ?.joinToString(",") { "[${it.lower},${it.upper}]" } ?: "none"
                            val prevFrameDurNs = previewRes?.get(CaptureResult.SENSOR_FRAME_DURATION)
                            val stillFrameDurNs = stillRes.get(CaptureResult.SENSOR_FRAME_DURATION)
                            sb.appendLine("--- Capture Latency Breakdown (Auto Still Probe) ---")
                            sb.appendLine("  T_submit->onCaptureStarted (HAL Shutter Lag): ${msDiff(tSubmitNs.get(), tCaptureStartedNs.get())}")
                            sb.appendLine("  T_started->onCaptureCompleted: ${msDiff(tCaptureStartedNs.get(), tResultDoneNs.get())} | T_started->onImageAvailable: ${msDiff(tCaptureStartedNs.get(), tImageAvailNs.get())}")
                            sb.appendLine("  T_submit->HardwareReady (Total HW Capture): ${msDiff(tSubmitNs.get(), tReadyNs)}")
                            sb.appendLine("  T_dngWrite: ${msDiff(tDngStartNs, tDngWriteDoneNs)} | T_exifPatch: ${msDiff(tDngWriteDoneNs, tExifDoneNs)} | DngBytes: ${tmpDng.length()}")
                            sb.appendLine("  T_submit->DngReady (Total Native): ${msDiff(tSubmitNs.get(), tExifDoneNs)} | DiagPreWait: ${msDiff(tDiagStartNs, tSubmitNs.get())}")
                            appendCamera2OpticalAndSensorApiDiag(sb, stillChars, dngResult, tmpDng)
                            sb.appendLine("  FpsRanges: $fpsRangesStr | PreviewFrameDur: ${prevFrameDurNs?.let { String.format(Locale.US, "%.1fms", it / 1e6) } ?: "n/a"} | StillFrameDur: ${stillFrameDurNs?.let { String.format(Locale.US, "%.1fms", it / 1e6) } ?: "n/a"}")
                            sb.appendLine("--- DNG IFD0 Tags (as written by DngCreator) ---")
                            appendDngIfd0Tags(sb, tmpDng)
                            try {
                                val exif = ExifInterface(tmpDng.absolutePath)
                                val ll = FloatArray(2)
                                val hasGps = exif.getLatLong(ll)
                                sb.appendLine("--- DNG EXIF & GPS Verification ---")
                                sb.appendLine("  Make=${exif.getAttribute(ExifInterface.TAG_MAKE)} Model=${exif.getAttribute(ExifInterface.TAG_MODEL)} Software=${exif.getAttribute(ExifInterface.TAG_SOFTWARE)}")
                                sb.appendLine("  DateTime=${exif.getAttribute(ExifInterface.TAG_DATETIME)} Orient=${exif.getAttribute(ExifInterface.TAG_ORIENTATION)}")
                                sb.appendLine("  Exp=${exif.getAttribute(ExifInterface.TAG_EXPOSURE_TIME)} ISO=${@Suppress("DEPRECATION") (exif.getAttribute(ExifInterface.TAG_ISO_SPEED_RATINGS) ?: exif.getAttribute("PhotographicSensitivity"))} FNum=${exif.getAttribute(ExifInterface.TAG_F_NUMBER)} Focal=${exif.getAttribute(ExifInterface.TAG_FOCAL_LENGTH)}")
                                sb.appendLine("  GPS=${if (hasGps) "${ll[0]}, ${ll[1]}" else "none"} (locFix=${diagLoc != null})")
                            } catch (_: Exception) {}

                            val aligned = resolvePreviewAlignedAsShotNeutral(dngResult, lastPreviewNeutral, lastPreviewAwbGains)
                            sb.appendLine("resolvePreviewAlignedAsShotNeutral => ${aligned?.joinToString(", ") { String.format(Locale.US, "%.5f", it) } ?: "null (no patch)"}")
                        } finally {
                            try { tmpDng.delete() } catch (_: Exception) {}
                        }
                    } else {
                        val tReadyNs = max(tResultDoneNs.get(), tImageAvailNs.get())
                        fun msDiff(a: Long, b: Long): String =
                            if (a > 0L && b > 0L) String.format(Locale.US, "%.1fms", (b - a) / 1_000_000.0) else "n/a"
                        sb.appendLine("--- Capture Latency Breakdown (Auto Still Probe) ---")
                        sb.appendLine("  T_submit->onCaptureStarted (HAL Shutter Lag): ${msDiff(tSubmitNs.get(), tCaptureStartedNs.get())}")
                        sb.appendLine("  T_started->onCaptureCompleted: ${msDiff(tCaptureStartedNs.get(), tResultDoneNs.get())} | T_started->onImageAvailable: ${msDiff(tCaptureStartedNs.get(), tImageAvailNs.get())}")
                        sb.appendLine("  T_submit->HardwareReady (Total HW Capture): ${msDiff(tSubmitNs.get(), tReadyNs)}")
                        sb.appendLine("--- Still Capture Format ---")
                        sb.appendLine("  Format=${img.format} Size=${img.width}x${img.height} (non-RAW lens)")
                    }
                    if (previewSnap != null) {
                        sb.appendLine("--- Center 50% Preview YUV->sRGB Linear Stats (TonemapInv=${previewSnap.usedTonemapInverse}) ---")
                        appendPreviewCenterStats(sb, previewSnap)
                    } else {
                        sb.appendLine("--- Center 50% Preview Stats ---")
                        sb.appendLine("  unavailable (SubPreviewFallback=$subPreviewDisabledByFallback)")
                    }
                } catch (e: Throwable) {
                    sb.appendLine("DIAG_EXCEPTION: ${e.message}")
                } finally {
                    try { img.close() } catch (_: Exception) {}
                }

                val reportStr = sb.toString()
                val safeLensTag = (activeLensId ?: "lens").replace(Regex("[^A-Za-z0-9_-]"), "_")
                val fileName = "camera_debug_${SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.US).format(Date())}_${safeLensTag}.txt"
                if (!skipSave) {
                    try {
                        val tmpTxt = File(activity.cacheDir, fileName)
                        tmpTxt.writeText(reportStr, Charsets.UTF_8)
                        saveCaptureToPicturesPhotonMeteor(tmpTxt, fileName, "text/plain")
                        tmpTxt.delete()
                    } catch (_: Exception) {}
                }

                activity.runOnUiThread {
                    result.success(mapOf("ok" to true, "report" to reportStr, "fileName" to if (skipSave) null else fileName))
                }
            }

            fun tryCompleteDiag() {
                if (diagImage.get() != null && diagResult.get() != null) {
                    finishDiag(null)
                }
            }

            val watchdog = Runnable { finishDiag("Diagnostics capture timed out") }
            handler.postDelayed(watchdog, 4500L)

            onDemandCaptureWaiting.set(true)
            stillRdr.setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                if (done.get() || tCaptureStartedNs.get() == 0L) {
                    img.close()
                    return@setOnImageAvailableListener
                }
                tImageAvailNs.set(System.nanoTime())
                diagImage.getAndSet(img)?.close()
                if (diagResult.get() != null) {
                    handler.removeCallbacks(watchdog)
                    tryCompleteDiag()
                }
            }, handler)

            try {
                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                req.addTarget(stillRdr.surface)
                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
                if (activeSupportsRaw) {
                    try { req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.COLOR_CORRECTION_ABERRATION_MODE, CameraMetadata.COLOR_CORRECTION_ABERRATION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.HOT_PIXEL_MODE, CameraMetadata.HOT_PIXEL_MODE_FAST) } catch (_: Exception) {}
                }
                tSubmitNs.set(System.nanoTime())
                session.capture(req.build(), object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureStarted(
                        s: CameraCaptureSession,
                        r: CaptureRequest,
                        timestamp: Long,
                        frameNumber: Long,
                    ) {
                        tCaptureStartedNs.set(System.nanoTime())
                    }

                    override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, cr: TotalCaptureResult) {
                        tResultDoneNs.set(System.nanoTime())
                        diagResult.set(cr)
                        if (diagImage.get() != null) {
                            handler.removeCallbacks(watchdog)
                            tryCompleteDiag()
                        }
                    }
                    override fun onCaptureFailed(s: CameraCaptureSession, r: CaptureRequest, f: android.hardware.camera2.CaptureFailure) {
                        handler.removeCallbacks(watchdog)
                        finishDiag("CaptureFailed reason=${f.reason}")
                    }
                }, handler)
            } catch (e: Throwable) {
                handler.removeCallbacks(watchdog)
                finishDiag(e.message ?: e.toString())
            }
        }
        handler.post { executeDiag() }
    }

    private fun fmtMat(m: android.hardware.camera2.params.ColorSpaceTransform?): String {
        if (m == null) return "null"
        val items = ArrayList<String>(9)
        for (r in 0 until 3) {
            for (c in 0 until 3) {
                val rat = m.getElement(c, r)
                val v = if (rat.denominator != 0) rat.toDouble() else Double.NaN
                items.add(String.format(Locale.US, "%.4f", v))
            }
        }
        return "[${items.joinToString(", ")}]"
    }

    private fun appendCharacteristicsDiag(sb: StringBuilder, chars: CameraCharacteristics) {
        val cfa = chars.get(CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT)
        val wl = chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL)
        val bl = chars.get(CameraCharacteristics.SENSOR_BLACK_LEVEL_PATTERN)
        val blStr = if (bl != null) "[${bl.getOffsetForIndex(0,0)}, ${bl.getOffsetForIndex(1,0)}, ${bl.getOffsetForIndex(0,1)}, ${bl.getOffsetForIndex(1,1)}]" else "null"
        val awbLockAvail = chars.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE)
        sb.appendLine("  CFA=$cfa WhiteLevel=$wl BlackLevel=$blStr AwbLockAvail=$awbLockAvail")
        sb.appendLine("  Ill1=${chars.get(CameraCharacteristics.SENSOR_REFERENCE_ILLUMINANT1)} Ill2=${chars.get(CameraCharacteristics.SENSOR_REFERENCE_ILLUMINANT2)}")
        sb.appendLine("  CM1=${fmtMat(chars.get(CameraCharacteristics.SENSOR_COLOR_TRANSFORM1))}")
        sb.appendLine("  CM2=${fmtMat(chars.get(CameraCharacteristics.SENSOR_COLOR_TRANSFORM2))}")
        sb.appendLine("  CC1=${fmtMat(chars.get(CameraCharacteristics.SENSOR_CALIBRATION_TRANSFORM1))}")
        sb.appendLine("  CC2=${fmtMat(chars.get(CameraCharacteristics.SENSOR_CALIBRATION_TRANSFORM2))}")
        sb.appendLine("  FM1=${fmtMat(chars.get(CameraCharacteristics.SENSOR_FORWARD_MATRIX1))}")
        sb.appendLine("  FM2=${fmtMat(chars.get(CameraCharacteristics.SENSOR_FORWARD_MATRIX2))}")
    }

    private fun appendCaptureResultDiag(sb: StringBuilder, res: TotalCaptureResult?, physId: String?) {
        if (res == null) {
            sb.appendLine("  null")
            return
        }
        fun dumpOne(prefix: String, r: CaptureResult) {
            val neut = r.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
            val neutStr = neut?.joinToString(", ") {
                if (it.denominator != 0) String.format(Locale.US, "%.5f", it.toDouble()) else "NaN"
            } ?: "null"
            val gains = r.get(CaptureResult.COLOR_CORRECTION_GAINS)
            val gainsStr = if (gains != null) {
                String.format(Locale.US, "[R=%.4f, Ge=%.4f, Go=%.4f, B=%.4f]", gains.red, gains.greenEven, gains.greenOdd, gains.blue)
            } else "null"
            val ccm = fmtMat(r.get(CaptureResult.COLOR_CORRECTION_TRANSFORM))
            val awbState = r.get(CaptureResult.CONTROL_AWB_STATE)
            val awbLock = r.get(CaptureResult.CONTROL_AWB_LOCK)
            val expNs = r.get(CaptureResult.SENSOR_EXPOSURE_TIME)
            val iso = r.get(CaptureResult.SENSOR_SENSITIVITY)
            val boost = r.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
            val dynBl = r.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)?.joinToString(", ") { String.format(Locale.US, "%.1f", it) } ?: "null"
            val tc = r.get(CaptureResult.TONEMAP_CURVE)
            val tcStr = if (tc != null) {
                val n = tc.getPointCount(0)
                val pts = listOf(0, n / 4, n / 2, (n * 3) / 4, max(0, n - 1)).distinct().map { idx ->
                    val pt = tc.getPoint(0, idx)
                    String.format(Locale.US, "(%.2f->%.2f)", pt.x, pt.y)
                }
                pts.joinToString(" ")
            } else "null"
            sb.appendLine("  [$prefix] Neutral=[$neutStr] Gains=$gainsStr")
            sb.appendLine("  [$prefix] CCM=$ccm")
            sb.appendLine("  [$prefix] AwbState=$awbState AwbLock=$awbLock ExpNs=$expNs ISO=$iso Boost=$boost DynBL=[$dynBl]")
            sb.appendLine("  [$prefix] Tonemap=$tcStr")
        }
        dumpOne("logical", res)
        if (physId != null) {
            val physRes: CaptureResult? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                res.physicalCameraTotalResults[physId]
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                @Suppress("DEPRECATION")
                res.physicalCameraResults[physId]
            } else null
            if (physRes != null) dumpOne("phys:$physId", physRes)
        }
    }

    private fun appendRawCenterStats(sb: StringBuilder, image: Image, chars: CameraCharacteristics, res: CaptureResult) {
        val w = image.width
        val h = image.height
        val cfa = chars.get(CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT)
            ?: CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_RGGB
        val dynBl = res.get(CaptureResult.SENSOR_DYNAMIC_BLACK_LEVEL)
        val staticBl = chars.get(CameraCharacteristics.SENSOR_BLACK_LEVEL_PATTERN)
        val bl = DoubleArray(4) { i ->
            when {
                dynBl != null && dynBl.size >= 4 -> dynBl[i].toDouble()
                staticBl != null -> staticBl.getOffsetForIndex(i % 2, i / 2).toDouble()
                else -> 0.0
            }
        }
        val wl = (chars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL) ?: 1023).toDouble().coerceAtLeast(64.0)
        val plane = image.planes[0]
        val buf = plane.buffer.duplicate().order(ByteOrder.LITTLE_ENDIAN)
        val rowStride = plane.rowStride
        val x0 = ((w / 4) and 1.inv()).coerceAtLeast(0)
        val x1 = (((w * 3) / 4) and 1.inv()).coerceAtMost(w - 2)
        val y0 = ((h / 4) and 1.inv()).coerceAtLeast(0)
        val y1 = (((h * 3) / 4) and 1.inv()).coerceAtMost(h - 2)
        val step = (max(2, min(x1 - x0, y1 - y0) / 48) and 1.inv()).coerceAtLeast(2)
        var sr = 0.0; var sg = 0.0; var sbSum = 0.0; var cnt = 0
        val gNorms = ArrayList<Double>(2500)
        var y = y0
        while (y < y1) {
            val r0 = y * rowStride; val r1 = (y + 1) * rowStride
            var x = x0
            while (x < x1) {
                val v00 = max(0.0, (buf.getShort(r0 + x * 2).toInt() and 0xFFFF) - bl[0])
                val v01 = max(0.0, (buf.getShort(r0 + (x + 1) * 2).toInt() and 0xFFFF) - bl[1])
                val v10 = max(0.0, (buf.getShort(r1 + x * 2).toInt() and 0xFFFF) - bl[2])
                val v11 = max(0.0, (buf.getShort(r1 + (x + 1) * 2).toInt() and 0xFFFF) - bl[3])
                val r: Double; val g: Double; val b: Double
                when (cfa) {
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GRBG -> { g = 0.5 * (v00 + v11); r = v01; b = v10 }
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_GBRG -> { g = 0.5 * (v00 + v11); b = v01; r = v10 }
                    CameraCharacteristics.SENSOR_INFO_COLOR_FILTER_ARRANGEMENT_BGGR -> { b = v00; g = 0.5 * (v01 + v10); r = v11 }
                    else -> { r = v00; g = 0.5 * (v01 + v10); b = v11 }
                }
                sr += r; sg += g; sbSum += b; cnt++
                gNorms.add(g / max(1.0, wl - bl[1]))
                x += step
            }
            y += step
        }
        if (cnt > 0 && gNorms.isNotEmpty()) {
            gNorms.sort()
            fun pct(p: Double) = gNorms[((gNorms.size - 1) * p).toInt().coerceIn(0, gNorms.size - 1)]
            val mr = sr / cnt; val mg = sg / cnt; val mb = sbSum / cnt
            sb.appendLine(String.format(Locale.US, "  Size=%dx%d MeanRGB=[%.1f, %.1f, %.1f] Ratio(R/G=%.4f, B/G=%.4f)", w, h, mr, mg, mb, mr / max(mg, 1e-4), mb / max(mg, 1e-4)))
            sb.appendLine(String.format(Locale.US, "  NormG Percentiles: P5=%.4f P25=%.4f P50=%.4f P75=%.4f P95=%.4f", pct(0.05), pct(0.25), pct(0.50), pct(0.75), pct(0.95)))
        }
    }

    private fun appendPreviewCenterStats(sb: StringBuilder, frame: SubPreviewFrame) {
        val w = frame.width; val h = frame.height
        val x0 = w / 4; val x1 = (w * 3) / 4; val y0 = h / 4; val y1 = (h * 3) / 4
        var sr = 0.0; var sg = 0.0; var sbSum = 0.0; var cnt = 0
        val ys = ArrayList<Double>((x1 - x0) * (y1 - y0))
        for (y in y0 until y1) {
            val row = y * w
            for (x in x0 until x1) {
                val idx = (row + x) * 4
                val r = srgbToLinLut[frame.rgba[idx].toInt() and 0xFF]
                val g = srgbToLinLut[frame.rgba[idx + 1].toInt() and 0xFF]
                val b = srgbToLinLut[frame.rgba[idx + 2].toInt() and 0xFF]
                sr += r; sg += g; sbSum += b; cnt++
                ys.add(0.2126 * r + 0.7152 * g + 0.0722 * b)
            }
        }
        if (cnt > 0 && ys.isNotEmpty()) {
            ys.sort()
            fun pct(p: Double) = ys[((ys.size - 1) * p).toInt().coerceIn(0, ys.size - 1)]
            val mr = sr / cnt; val mg = sg / cnt; val mb = sbSum / cnt
            sb.appendLine(String.format(Locale.US, "  Size=%dx%d FullAvgLinY=%.4f CenterMeanLinRGB=[%.4f, %.4f, %.4f] Ratio(R/G=%.4f, B/G=%.4f)", w, h, frame.previewAvgLinY, mr, mg, mb, mr / max(mg, 1e-4), mb / max(mg, 1e-4)))
            sb.appendLine(String.format(Locale.US, "  LinY Percentiles: P5=%.4f P25=%.4f P50=%.4f P75=%.4f P95=%.4f", pct(0.05), pct(0.25), pct(0.50), pct(0.75), pct(0.95)))
        }
    }

    private fun appendDngIfd0Tags(sb: StringBuilder, dngFile: File) {
        val wanted = mapOf(
            0xC628 to "AsShotNeutral",
            0xC621 to "ColorMatrix1",
            0xC622 to "ColorMatrix2",
            0xC623 to "CameraCalibration1",
            0xC624 to "CameraCalibration2",
            0xC627 to "AnalogBalance",
            0xC714 to "ForwardMatrix1",
            0xC715 to "ForwardMatrix2",
            0xC65A to "CalibrationIlluminant1",
            0xC65B to "CalibrationIlluminant2",
            0xC62A to "BaselineExposure",
        )
        RandomAccessFile(dngFile, "r").use { raf ->
            if (raf.length() < 16L) return
            val hdr = ByteArray(8)
            raf.readFully(hdr)
            val order = when {
                hdr[0] == 'I'.code.toByte() && hdr[1] == 'I'.code.toByte() -> ByteOrder.LITTLE_ENDIAN
                hdr[0] == 'M'.code.toByte() && hdr[1] == 'M'.code.toByte() -> ByteOrder.BIG_ENDIAN
                else -> return
            }
            val ifdOff = ByteBuffer.wrap(hdr).order(order).getInt(4).toLong() and 0xFFFFFFFFL
            raf.seek(ifdOff)
            val cntBytes = ByteArray(2); raf.readFully(cntBytes)
            val entryCount = ByteBuffer.wrap(cntBytes).order(order).short.toInt() and 0xFFFF
            val entryBuf = ByteArray(12)
            for (i in 0 until entryCount) {
                raf.seek(ifdOff + 2L + i * 12L)
                raf.readFully(entryBuf)
                val eb = ByteBuffer.wrap(entryBuf).order(order)
                val tag = eb.getShort(0).toInt() and 0xFFFF
                val name = wanted[tag] ?: continue
                val type = eb.getShort(2).toInt() and 0xFFFF
                val count = eb.getInt(4)
                val valOff = eb.getInt(8).toLong() and 0xFFFFFFFFL
                if ((type == 5 || type == 10) && count in 1..12 && valOff + count * 8L <= raf.length()) {
                    val vBuf = ByteArray(count * 8)
                    raf.seek(valOff); raf.readFully(vBuf)
                    val bb = ByteBuffer.wrap(vBuf).order(order)
                    val vals = (0 until count).map { idx ->
                        val n = if (type == 10) bb.getInt(idx * 8).toDouble() else (bb.getInt(idx * 8).toLong() and 0xFFFFFFFFL).toDouble()
                        val d = if (type == 10) bb.getInt(idx * 8 + 4).toDouble() else (bb.getInt(idx * 8 + 4).toLong() and 0xFFFFFFFFL).toDouble()
                        if (d != 0.0) String.format(Locale.US, "%.4f", n / d) else "NaN"
                    }
                    sb.appendLine("  $name=[${vals.joinToString(", ")}]")
                } else if (type == 3 && count == 1) {
                    val v = eb.getShort(8).toInt() and 0xFFFF
                    sb.appendLine("  $name=$v")
                }
            }
        }
    }

    fun getCameraEnvironmentReport(): Map<String, Any?> {
        val camPerm = androidx.core.content.ContextCompat.checkSelfPermission(
            activity, android.Manifest.permission.CAMERA
        ) == android.content.pm.PackageManager.PERMISSION_GRANTED
        val fineLoc = androidx.core.content.ContextCompat.checkSelfPermission(
            activity, android.Manifest.permission.ACCESS_FINE_LOCATION
        ) == android.content.pm.PackageManager.PERMISSION_GRANTED
        val coarseLoc = androidx.core.content.ContextCompat.checkSelfPermission(
            activity, android.Manifest.permission.ACCESS_COARSE_LOCATION
        ) == android.content.pm.PackageManager.PERMISSION_GRANTED
        val mediaPerm = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            androidx.core.content.ContextCompat.checkSelfPermission(
                activity, android.Manifest.permission.READ_MEDIA_IMAGES
            ) == android.content.pm.PackageManager.PERMISSION_GRANTED
        } else {
            androidx.core.content.ContextCompat.checkSelfPermission(
                activity, android.Manifest.permission.READ_EXTERNAL_STORAGE
            ) == android.content.pm.PackageManager.PERMISSION_GRANTED
        }

        val camDetails = mutableListOf<String>()
        try {
            for (id in cameraManager.cameraIdList) {
                val cc = cameraManager.getCameraCharacteristics(id)
                val lf = cc.get(CameraCharacteristics.LENS_FACING)
                if (lf != CameraCharacteristics.LENS_FACING_BACK && lf != CameraCharacteristics.LENS_FACING_FRONT) continue
                val facingTag = if (lf == CameraCharacteristics.LENS_FACING_FRONT) "FRONT" else "BACK"
                val hw = when (cc.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)) {
                    CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY -> "LEGACY"
                    CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED -> "LIMITED"
                    CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_FULL -> "FULL"
                    CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_3 -> "LEVEL_3"
                    else -> "OTHER"
                }
                val caps = cc.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                val hasRaw = caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW)
                val hasManual = caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)
                val phys = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    cc.physicalCameraIds.joinToString(",")
                } else ""
                val focals = cc.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    ?.joinToString(",") { String.format(Locale.US, "%.2f", it) } ?: "n/a"
                val zRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    cc.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                } else null
                val zStr = if (zRange != null) {
                    String.format(Locale.US, "%.2f..%.2f", zRange.lower, zRange.upper)
                } else {
                    val maxDig = cc.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1.0f
                    String.format(Locale.US, "1.00..%.2f", maxDig)
                }
                val cOrient = cc.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: -1
                val cPhysStr = cc.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    ?.let { String.format(Locale.US, "%.2fx%.2f", it.width, it.height) } ?: "n/a"
                camDetails.add("id=$id facing=$facingTag hw=$hw raw=$hasRaw manual=$hasManual orient=$cOrient focal=[$focals] physSize=$cPhysStr zoom=[$zStr] phys=[$phys]")
            }
            // Probe hidden numeric IDs not exposed in cameraIdList (diagnostics for OEM HALs like vivo/OPPO/Xiaomi)
            val exposedSet = cameraManager.cameraIdList.toSet()
            for (probeId in oemHiddenCameraIdProbes) {
                if (exposedSet.contains(probeId)) continue
                try {
                    val hcc = cameraManager.getCameraCharacteristics(probeId)
                    val hlf = hcc.get(CameraCharacteristics.LENS_FACING)
                    val hFacing = when (hlf) {
                        CameraCharacteristics.LENS_FACING_FRONT -> "FRONT"
                        CameraCharacteristics.LENS_FACING_BACK -> "BACK"
                        else -> "EXT"
                    }
                    val hHw = when (hcc.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)) {
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_3 -> "LEVEL_3"
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_FULL -> "FULL"
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED -> "LIMITED"
                        CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY -> "LEGACY"
                        else -> "EXT"
                    }
                    val hCaps = hcc.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                    val hMap = hcc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                    val hRawSizes = hMap?.getOutputSizes(ImageFormat.RAW_SENSOR)
                    val hJpgSizes = hMap?.getOutputSizes(ImageFormat.JPEG)
                    val hRaw = hCaps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_RAW) && !hRawSizes.isNullOrEmpty()
                    val hFocalsArr = hcc.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    val hFocals = hFocalsArr?.joinToString(",") { String.format(Locale.US, "%.2f", it) } ?: "n/a"
                    val hPhys = hcc.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                    val hF35Str = if (hFocalsArr != null && hFocalsArr.isNotEmpty() && hPhys != null && hPhys.width > 0f) {
                        String.format(Locale.US, "%.1fmm", (hFocalsArr[0].toDouble() / hPhys.width.toDouble()) * 36.0)
                    } else "n/a"
                    val hRawMax = hRawSizes?.maxByOrNull { it.width.toLong() * it.height.toLong() }?.let { "${it.width}x${it.height}" } ?: "none"
                    val hJpgMax = hJpgSizes?.maxByOrNull { it.width.toLong() * it.height.toLong() }?.let { "${it.width}x${it.height}" } ?: "none"
                    val hPhysStr = hPhys?.let { String.format(Locale.US, "%.2fx%.2f", it.width, it.height) } ?: "n/a"
                    val hOrient = hcc.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: -1
                    camDetails.add("hiddenId=$probeId facing=$hFacing hw=$hHw raw=$hRaw orient=$hOrient focal=[$hFocals] f35=$hF35Str rawMax=$hRawMax jpgMax=$hJpgMax physSize=$hPhysStr")
                } catch (_: Exception) {}
            }
        } catch (e: Exception) {
            camDetails.add("enumError=${e.message}")
        }

        val prof = platformProfile
        val pol = platformPolicy
        val sb = StringBuilder()
        sb.appendLine("--- Environment & Hardware Audit ---")
        sb.appendLine("Device: ${Build.MANUFACTURER} ${Build.MODEL} (${Build.DEVICE}) | Android SDK ${Build.VERSION.SDK_INT} (${Build.VERSION.RELEASE})")
        sb.appendLine("PlatformProfile: socFamily=${prof.socFamily} socMfg=${prof.socManufacturer} socModel=${prof.socModel} hw=${prof.hardware} board=${prof.board} platformProp=${prof.platformProp} brand=${prof.brand} rom=${prof.romLabel}")
        sb.appendLine("ActivePolicy: preferStandalone=${pol.preferStandaloneOverPhysicalRaw} avoidPhysPreview=${pol.avoidPhysicalPreviewBinding} disableVideoStabOnPhys=${pol.disableVideoStabOnPhysicalSub} cooldownMs=${pol.closeCooldownMs} conservativeZsl=${pol.conservativeZsl} probeHiddenIds=${pol.allowHiddenIdProbing} blockManualCcmAwbAuto=${pol.blockManualCcmWhenAwbAuto}")
        if (!lastOpenFallbackEvent.isNullOrEmpty()) {
            sb.appendLine("LastOpenFallback: $lastOpenFallbackEvent")
        }
        sb.appendLine("SurfaceHealth: textureId=${textureEntry?.id() ?: -1L} recreateCount=$textureRecreateCount lastEvent=${lastSurfaceHealthEvent ?: "none"}")
        sb.appendLine("Permissions: CAMERA=$camPerm | LOCATION=${fineLoc || coarseLoc} (fine=$fineLoc) | READ_MEDIA=$mediaPerm")
        val diagMaxAeRegions = activeMaxAeRegions()
        val diagAeRegions = aeRegions?.joinToString(prefix = "[", postfix = "]") { "${it.rect}@w${it.meteringWeight}" } ?: "null"
        sb.appendLine("AfAeLock: mode=$lockMode holdActive=$lockedAeHoldActive manualHold=$lockedAeUseManualHold remeterPending=$remeterPending expNs=$lockedAeExposureNs iso=$lockedAeIso boost=$lockedAePostRawBoost maxAeRegions=$diagMaxAeRegions aeStrategy=${activeAeMeteringStrategyLabel(diagMaxAeRegions)} aeRegions=$diagAeRegions")
        sb.appendLine("RearLogicalCameras (${camDetails.size}):")
        for (line in camDetails) {
            sb.appendLine("  $line")
        }

        return mapOf(
            "device" to "${Build.MANUFACTURER} ${Build.MODEL}",
            "sdk" to Build.VERSION.SDK_INT,
            "socFamily" to prof.socFamily,
            "romLabel" to prof.romLabel,
            "platformPolicy" to mapOf(
                "preferStandaloneOverPhysicalRaw" to pol.preferStandaloneOverPhysicalRaw,
                "avoidPhysicalPreviewBinding" to pol.avoidPhysicalPreviewBinding,
                "disableVideoStabOnPhysicalSub" to pol.disableVideoStabOnPhysicalSub,
                "closeCooldownMs" to pol.closeCooldownMs,
                "conservativeZsl" to pol.conservativeZsl,
                "allowHiddenIdProbing" to pol.allowHiddenIdProbing,
                "blockManualCcmWhenAwbAuto" to pol.blockManualCcmWhenAwbAuto,
            ),
            "hasCameraPerm" to camPerm,
            "hasLocationPerm" to (fineLoc || coarseLoc),
            "hasMediaPerm" to mediaPerm,
            "rearCameraCount" to camDetails.size,
            "report" to sb.toString().trimEnd(),
        )
    }

    fun probeActivePreviewHealth(result: MethodChannel.Result) {
        ensureCameraThread()
        val handler = cameraHandler!!
        val startMs = System.currentTimeMillis()
        fun check() {
            val device = cameraDevice
            val session = captureSession
            if (device == null || session == null) {
                activity.runOnUiThread {
                    result.success(mapOf("opened" to false, "blackScreen" to true, "error" to "Session not open"))
                }
                return
            }
            val elapsed = System.currentTimeMillis() - startMs
            val frames = previewFrameCount
            val snap = lastPreviewSnapshot.get()
            val prevRes = lastPreviewCaptureResult
            val snapFresh = subPreviewDisabledByFallback || (snap != null && snap.capturedMs >= cameraSessionOpenedMs)
            if ((frames < 2L || !snapFresh || prevRes == null) && elapsed < 750L) {
                handler.postDelayed({ check() }, 70L)
                return
            }
            val measuredFps = if (emaPreviewFrameDeltaMs > 0.1) 1000.0 / emaPreviewFrameDeltaMs else 0.0
            val avgLinY = snap?.previewAvgLinY ?: lastPreviewAvgLinY
            val iso = prevRes?.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
            val expNs = prevRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
            val awbState = prevRes?.get(CaptureResult.CONTROL_AWB_STATE) ?: -1
            val blackScreen = frames <= 0L || (!subPreviewDisabledByFallback && snap == null) || (avgLinY <= 1e-4 && iso == 0)
            val (subCorrupt, subBlackBorderFrac) = inspectSubPreviewCorruption(snap)
            activity.runOnUiThread {
                result.success(mapOf(
                    "opened" to true,
                    "previewFrames" to frames,
                    "measuredFps" to measuredFps,
                    "subPreviewActive" to !subPreviewDisabledByFallback,
                    "subPreviewFallback" to subPreviewDisabledByFallback,
                    "subPreviewCorrupt" to subCorrupt,
                    "subPreviewBlackBorderFrac" to subBlackBorderFrac,
                    "previewBoundToPhysical" to previewBoundToPhysical,
                    "previewAvgLinY" to avgLinY,
                    "blackScreen" to blackScreen,
                    "iso" to iso,
                    "expNs" to expNs,
                    "awbState" to awbState,
                    "supportsRaw" to activeSupportsRaw,
                    "zslActive" to isZslRingActive(),
                ))
            }
        }
        handler.post { check() }
    }

    fun probeAndCalibrateActiveLens(
        slotLabel: String?,
        testManualShutter: Boolean,
        result: MethodChannel.Result,
    ) {
        ensureCameraThread()
        val handler = cameraHandler!!
        val waitStartMs = System.currentTimeMillis()
        if (autoDarkSlowShutterActive) {
            clearAutoDarkSlowShutter()
            handler.post { updateRepeatingPreview(triggerAf = false) }
        }
        fun executeProbe() {
            val device = cameraDevice
            val session = captureSession
            val stillRdr = stillReader
            val logicalChars = activeChars
            val stillChars = activeStillChars ?: logicalChars
            if (device == null || session == null || stillRdr == null || logicalChars == null || stillChars == null) {
                activity.runOnUiThread {
                    result.success(mapOf(
                        "ok" to false,
                        "opened" to false,
                        "error" to "Camera is not open",
                        "report" to "ERROR: Camera session not open for ${slotLabel ?: activeLensId}",
                    ))
                }
                return
            }

            val snapNow = lastPreviewSnapshot.get()
            val snapFresh = subPreviewDisabledByFallback ||
                (snapNow != null && snapNow.capturedMs >= cameraSessionOpenedMs)
            val prevResNow = lastPreviewCaptureResult
            val aeStateNow = prevResNow?.get(CaptureResult.CONTROL_AE_STATE)
            val aeSettled = aeStateNow == CameraMetadata.CONTROL_AE_STATE_CONVERGED ||
                aeStateNow == CameraMetadata.CONTROL_AE_STATE_LOCKED
            val awbStateNow = prevResNow?.get(CaptureResult.CONTROL_AWB_STATE)
            val awbSettled = awbStateNow == CameraMetadata.CONTROL_AWB_STATE_CONVERGED ||
                awbStateNow == CameraMetadata.CONTROL_AWB_STATE_LOCKED
            val elapsedWait = System.currentTimeMillis() - waitStartMs
            if (((!snapFresh || prevResNow == null || previewFrameCount < 4L) && elapsedWait < 1200L) ||
                ((!aeSettled || !awbSettled) && elapsedWait < 1600L)
            ) {
                handler.postDelayed({ executeProbe() }, 80L)
                return
            }

            if (!capturingNow.compareAndSet(false, true)) {
                activity.runOnUiThread {
                    result.success(mapOf(
                        "ok" to false,
                        "opened" to true,
                        "error" to "Capture already in progress",
                        "report" to "ERROR: Capture already in progress for ${slotLabel ?: activeLensId}",
                    ))
                }
                return
            }

            val tProbeStartNs = System.nanoTime()
            captureStartedMs = System.currentTimeMillis()
            val previewSnap = lastPreviewSnapshot.get()
            val previewRes = lastPreviewCaptureResult
            val physId = activePhysicalCameraId
            val autoPreviewFps = if (emaPreviewFrameDeltaMs > 0.1) 1000.0 / emaPreviewFrameDeltaMs else 0.0
            val previewIso = previewRes?.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
            val previewExpNs = previewRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
            val previewBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                previewRes?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: 100
            } else 100
            val blackScreen = previewFrameCount <= 0L || (!subPreviewDisabledByFallback && previewSnap == null)

            val focals = stillChars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                ?.joinToString(",") { String.format(Locale.US, "%.2fmm", it) } ?: "none"
            val activeArr = stillChars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            val activeArrStr = if (activeArr != null) "${activeArr.width()}x${activeArr.height()}" else "none"

            val sb = StringBuilder()
            sb.appendLine("=== Auto-Calibration & Full Multi-Condition Diagnostics: ${slotLabel ?: activeLensId} ===")
            sb.appendLine("Device: ${Build.MANUFACTURER} ${Build.MODEL} (SDK ${Build.VERSION.SDK_INT})")
            val facingDiag = if (activeLensFacing == CameraCharacteristics.LENS_FACING_FRONT) "FRONT" else "BACK"
            sb.appendLine("ActiveLensId: $activeLensId | Facing: $facingDiag | AfSupported: ${isAfSupported(logicalChars)} | OpenCamId: $activeOpenCameraId | PhysicalId: ${physId ?: "none"} | ZoomOverride: ${activeZoomRatio ?: "none"} | SupportsRaw: $activeSupportsRaw")
            val probeFlashSrc = resolveFlashSource(logicalChars, activeOpenCameraId, activeLensId, activeLensFacing)
            val probeNativeFlash = logicalChars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
            sb.appendLine("Focal: $focals | ActiveArray: $activeArrStr | PreviewSize: ${previewSize.width}x${previewSize.height} | SensorOrient: $sensorOrientation | DevRot: $deviceRotationDeg | CaptureOrientDeg: ${computeCaptureOrientationDeg()}")
            sb.appendLine(String.format(Locale.US, "OrientSensor: %s | Gravity: (%.2f, %.2f, %.2f) | RawDeg: %d", orientationSensorTypeName, lastGravityX, lastGravityY, lastGravityZ, lastRawOrientationDeg))
            sb.appendLine("Flash: source=${probeFlashSrc.wire} | nativeHw=$probeNativeFlash | auxCamId=${auxFlashCameraId ?: "none"} | auxUnavailable=$auxTorchUnavailable | FlashForceOffRetries=$flashTorchForceOffRetries | AutoDarkSlow=$autoDarkSlowShutterActive")
            sb.appendLine("TonemapInvActive: ${lastPreviewTonemapRemapU8 != null} (pts=$lastPreviewTonemapPoints) | PreviewBoundToPhys: $previewBoundToPhysical | SubPreviewFallback: $subPreviewDisabledByFallback | BlackScreen: $blackScreen")
            if (previewSnap != null) {
                sb.appendLine("YUVLayout: ${previewSnap.yuvLayoutInfo} | PreviewAgeMs: ${captureStartedMs - previewSnap.capturedMs}")
            }

            // Full pipeline, sensor & ZSL capabilities (restored from runCameraDiagnostics)
            val hwLevel = when (logicalChars.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)) {
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY -> "LEGACY"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_LIMITED -> "LIMITED"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_FULL -> "FULL"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_3 -> "LEVEL_3"
                CameraMetadata.INFO_SUPPORTED_HARDWARE_LEVEL_EXTERNAL -> "EXTERNAL"
                else -> "UNKNOWN"
            }
            val pipeDepth = logicalChars.get(CameraCharacteristics.REQUEST_PIPELINE_MAX_DEPTH)
            val caps = logicalChars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
            val capNames = mutableListOf<String>()
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_RAW)) capNames.add("RAW")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)) capNames.add("MANUAL_SENSOR")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_PRIVATE_REPROCESSING)) capNames.add("PRIVATE_REPROC")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_YUV_REPROCESSING)) capNames.add("YUV_REPROC")
            if (caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_BURST_CAPTURE)) capNames.add("BURST")
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA)) capNames.add("LOGICAL_MULTI_CAM")
            val isoRangeDiag = stillChars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            val boostRangeDiag = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stillChars.get(CameraCharacteristics.CONTROL_POST_RAW_SENSITIVITY_BOOST_RANGE)
            } else null
            val logExpRange = logicalChars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
            val physExpRange = if (stillChars !== logicalChars) stillChars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE) else null
            val (effMinNs, effMaxNs) = resolveEffectiveExposureRange()
            val stillMapDiag = stillChars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val rawOutSizes = stillMapDiag?.getOutputSizes(ImageFormat.RAW_SENSOR)
            val selRawSize = rawOutSizes?.let { chooseHardwareBinnedStillSize(it) }
            val rawMinDurMs = selRawSize?.let { (stillMapDiag.getOutputMinFrameDuration(ImageFormat.RAW_SENSOR, it) / 1e6) }
            val rawStallDurMs = selRawSize?.let { (stillMapDiag.getOutputStallDuration(ImageFormat.RAW_SENSOR, it) / 1e6) }
            val fpsRangesStr = logicalChars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?.joinToString(",") { "[${it.lower},${it.upper}]" } ?: "none"
            val zslBufCounts = synchronized(zslLock) { Pair(zslImages.size, zslResults.size) }
            val lscPresent = previewRes?.get(CaptureResult.STATISTICS_LENS_SHADING_CORRECTION_MAP) != null

            sb.appendLine("--- Pipeline, Sensor & ZSL Capabilities ---")
            sb.appendLine("  HWLevel=$hwLevel | PipelineMaxDepth=$pipeDepth | Caps=[${capNames.joinToString(",")}]")
            sb.appendLine("  IsoRange=${isoRangeDiag?.let { "${it.lower}..${it.upper}" } ?: "none"} | PostRawBoostRange=${boostRangeDiag?.let { "${it.lower}..${it.upper}" } ?: "none"}")
            sb.appendLine("  ExpRange: logical=${logExpRange?.let { String.format(Locale.US, "%.3f..%.1fms", it.lower / 1e6, it.upper / 1e6) } ?: "none"} | physical=${physExpRange?.let { String.format(Locale.US, "%.3f..%.1fms", it.lower / 1e6, it.upper / 1e6) } ?: "same"} | effective=${String.format(Locale.US, "%.3f..%.1fms", effMinNs / 1e6, effMaxNs / 1e6)}")
            sb.appendLine("  FpsRanges: $fpsRangesStr")
            sb.appendLine("  SelectedRawSize=${selRawSize?.let { "${it.width}x${it.height}" } ?: "none"} | RawMinFrameDur=${rawMinDurMs?.let { String.format(Locale.US, "%.1fms", it) } ?: "n/a"} | RawStallDur=${rawStallDurMs?.let { String.format(Locale.US, "%.1fms", it) } ?: "n/a"}")
            sb.appendLine("  ZslRingActive=${isZslRingActive()} | ZslFallbackDisabled=$zslFallbackDisabled | ZslRingImages=${zslBufCounts.first} | ZslRingResults=${zslBufCounts.second} | PreviewLscMap=$lscPresent")
            sb.appendLine("  PreviewMeasuredFps=${String.format(Locale.US, "%.1ffps", autoPreviewFps)} (emaDelta=${String.format(Locale.US, "%.1fms", emaPreviewFrameDeltaMs)}, frames=$previewFrameCount) | AeState=${previewRes?.get(CaptureResult.CONTROL_AE_STATE)} | AfState=${previewRes?.get(CaptureResult.CONTROL_AF_STATE)} | AwbState=${previewRes?.get(CaptureResult.CONTROL_AWB_STATE)}")

            val warnings = mutableListOf<String>()
            var apiMetaDiag: Map<String, Any?> = emptyMap()
            val (subPreviewCorrupt, subBlackBorderFrac) = inspectSubPreviewCorruption(previewSnap)
            var rawCorruptDetected = activeSupportsRaw && lastRawBufferCorrupt
            if (blackScreen) warnings.add("BLACK_SCREEN")
            if (subPreviewDisabledByFallback) warnings.add("SUBPREVIEW_FALLBACK")
            if (subPreviewCorrupt) {
                warnings.add("SUBPREVIEW_CORRUPT")
                sb.appendLine(String.format(Locale.US, "  [WARN] SubPreview border corruption detected: blackBorder=%.1f%%", subBlackBorderFrac * 100.0))
            }

            // Condition A: Scheme B ZSL Ring Buffer Probe (with real DNG write timing)
            var zslHit = false
            var zslAgeMs = -1L
            sb.appendLine("--- Condition A: ZSL Ring Buffer Probe (Scheme B Live Shutter) ---")
            if (isZslRingActive()) {
                val tZslStartNs = System.nanoTime()
                val zslMatched = popMatchedZslFrame()
                val tZslGrabNs = System.nanoTime()
                if (zslMatched != null) {
                    zslHit = true
                    zslAgeMs = zslMatched.third
                    val (zImg, zRes, _) = zslMatched
                    val tmpZsl = File(activity.cacheDir, "pm_calib_zsl_${System.currentTimeMillis()}.dng")
                    try {
                        val tZDngStart = System.nanoTime()
                        val zPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                            zRes.physicalCameraTotalResults[physId]
                        } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                            @Suppress("DEPRECATION")
                            zRes.physicalCameraResults[physId]
                        } else null
                        val zDngRes: CaptureResult = zPhysRes ?: zRes
                        val zdng = DngCreator(stillChars, zDngRes)
                        zdng.setOrientation(sensorOrientToExif(computeCaptureOrientationDeg()))
                        zdng.setDescription("Photon Meteor RAW")
                        FileOutputStream(tmpZsl).use { fos -> zdng.writeByteBuffer(fos, Size(zImg.width, zImg.height), ByteBuffer.wrap(zImg.bytes).order(ByteOrder.nativeOrder()), 0L) }
                        zdng.close()
                        val tZDngDone = System.nanoTime()
                        try { ensureDngExifMetadataInPlace(tmpZsl, stillChars, zDngRes, zRes) } catch (_: Exception) {}
                        val tZExifDone = System.nanoTime()
                        val zExp = zDngRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: zRes.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        val zIso = zDngRes.get(CaptureResult.SENSOR_SENSITIVITY) ?: zRes.get(CaptureResult.SENSOR_SENSITIVITY)
                        val zBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                            zDngRes.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: zRes.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                        } else null
                        sb.appendLine("  ZSL_HIT=true | T_zslGrab=${String.format(Locale.US, "%.2fms", (tZslGrabNs - tZslStartNs) / 1e6)} | FrameAge=${zslAgeMs}ms | DngWrite=${String.format(Locale.US, "%.1fms", (tZDngDone - tZDngStart) / 1e6)} | ExifPatch=${String.format(Locale.US, "%.1fms", (tZExifDone - tZDngDone) / 1e6)} | DngBytes=${tmpZsl.length()}")
                        sb.appendLine("  ZSL ExpNs=$zExp ISO=$zIso Boost=$zBoost | TotalZslNative=${String.format(Locale.US, "%.1fms", (tZExifDone - tZslStartNs) / 1e6)}")
                    } catch (e: Throwable) {
                        sb.appendLine("  ZSL_HIT=true | ZSL_DNG_ERROR=${e.message}")
                    } finally {

                        try { tmpZsl.delete() } catch (_: Exception) {}
                    }
                } else {
                    sb.appendLine("  ZSL_HIT=false (ring empty; images=${zslBufCounts.first}, results=${zslBufCounts.second})")
                }
            } else {
                sb.appendLine("  ZslRingActive=false (zslFallbackDisabled=$zslFallbackDisabled)")
            }

            appendDistortionDiag(sb, stillChars, previewRes, null)
            sb.appendLine("--- Logical CameraCharacteristics ---")
            appendCharacteristicsDiag(sb, logicalChars)
            if (stillChars !== logicalChars) {
                sb.appendLine("--- Physical CameraCharacteristics ($physId) ---")
                appendCharacteristicsDiag(sb, stillChars)
            }
            sb.appendLine("--- Live Preview CaptureResult ---")
            appendCaptureResultDiag(sb, previewRes, physId)

            val tSubmitNs = AtomicLong(0L)
            val tCaptureStartedNs = AtomicLong(0L)
            val tResultDoneNs = AtomicLong(0L)
            val tImageAvailNs = AtomicLong(0L)
            val done = AtomicBoolean(false)
            val probeImage = AtomicReference<Image?>(null)
            val probeResult = AtomicReference<TotalCaptureResult?>(null)

            fun finishWithManualCheck(
                ok: Boolean,
                err: String?,
                wbR: Double,
                wbB: Double,
                evBias: Double,
                hiBias: Double,
                shBias: Double,
                stillIso: Int,
                stillExpNs: Long,
                halLagMs: Double,
                dngReadyMs: Double,
                exifComplete: Boolean,
                hasGps: Boolean,
                lowLightWarning: Boolean,
                isoClamped: Boolean,
            ) {
                fun emitFinal(manualTested: Boolean, manualExpAppliedNs: Long, recoveredFps: Double, lowFpsLatch: Boolean) {
                    var score = 100
                    if (!ok) score -= 50
                    if (blackScreen) score -= 45
                    if (rawCorruptDetected) score -= 60
                    if (subPreviewCorrupt) score -= 25
                    if (!activeSupportsRaw) score -= 18
                    if (subPreviewDisabledByFallback) score -= 12
                    if (lowLightWarning) score -= 10
                    if (isoClamped) score -= 8
                    if (lowFpsLatch) score -= 15
                    if (!exifComplete) score -= 6
                    score = score.coerceIn(0, 100)
                    val oisModes = stillChars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                    val oisSupported = oisModes?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true
                    val halMaxExpMs = if (manualTested && manualExpAppliedNs > 5_000_000L && manualExpAppliedNs < 170_000_000L) {
                        manualExpAppliedNs / 1e6
                    } else {
                        0.0
                    }
                    sb.appendLine("--- Final Calibration Summary ---")
                    sb.appendLine("  ok=$ok score=$score warnings=${if (warnings.isEmpty()) "none" else warnings.joinToString(",")}")
                    sb.appendLine(String.format(Locale.US, "  SmartCaps: OIS=%s | HalManualExpCap=%s", oisSupported, if (halMaxExpMs > 0.0) String.format(Locale.US, "%.1fms", halMaxExpMs) else "unclamped"))
                    sb.appendLine(String.format(Locale.US, "  Biases: wbR=%.3f wbB=%.3f ev=%+.2f hi=%+.2f sh=%+.2f", wbR, wbB, evBias, hiBias, shBias))
                    if (err != null) sb.appendLine("  Error: $err")

                    activity.runOnUiThread {
                        result.success(mapOf(
                            "ok" to ok,
                            "opened" to true,
                            "error" to err,
                            "blackScreen" to blackScreen,
                            "rawCorrupt" to rawCorruptDetected,
                            "subPreviewCorrupt" to subPreviewCorrupt,
                            "subPreviewFallback" to subPreviewDisabledByFallback,
                            "zslActive" to isZslRingActive(),
                            "zslHit" to zslHit,
                            "measuredFps" to autoPreviewFps,
                            "previewAvgLinY" to (previewSnap?.previewAvgLinY ?: lastPreviewAvgLinY),
                            "lowLightWarning" to lowLightWarning,
                            "isoClamped" to isoClamped,
                            "previewIso" to previewIso,
                            "stillIso" to stillIso,
                            "manualShutterTested" to manualTested,
                            "manualShutterAppliedNs" to manualExpAppliedNs,
                            "manualShutterRecoveredFps" to recoveredFps,
                            "lowFpsLatchDetected" to lowFpsLatch,
                            "halShutterLagMs" to halLagMs,
                            "dngReadyMs" to dngReadyMs,
                            "exifComplete" to exifComplete,
                            "hasGps" to hasGps,
                            "flashSource" to probeFlashSrc.wire,
                            "orientSensor" to orientationSensorTypeName,
                            "wbGainR" to wbR,
                            "wbGainB" to wbB,
                            "exposureBiasEv" to evBias,
                            "highlightsBias" to hiBias,
                            "shadowsBias" to shBias,
                            "oisSupported" to oisSupported,
                            "halMaxExpMs" to halMaxExpMs,
                            "lscAvailable" to (apiMetaDiag["lscAvailable"] ?: false),
                            "lscIsIdentity" to (apiMetaDiag["lscIsIdentity"] ?: true),
                            "lscMaxGain" to (apiMetaDiag["lscMaxGain"] ?: 1.0),
                            "noiseProfileAvailable" to (apiMetaDiag["noiseProfileAvailable"] ?: false),
                            "dynWhiteLevel" to apiMetaDiag["dynWhiteLevel"],
                            "staticWhiteLevel" to apiMetaDiag["staticWhiteLevel"],
                            "hotPixelMapCount" to (apiMetaDiag["hotPixelMapCount"] ?: 0),
                            "oisModeActive" to (apiMetaDiag["oisModeActive"] ?: false),
                            "oisSampleCount" to (apiMetaDiag["oisSampleCount"] ?: 0),
                            "rollingShutterMs" to (apiMetaDiag["rollingShutterMs"] ?: -1.0),
                            "warnings" to warnings.toList(),
                            "score" to score,
                            "report" to sb.toString().trimEnd(),
                        ))
                    }
                }

                if (!testManualShutter || !ok) {
                    emitFinal(false, 0L, autoPreviewFps, false)
                    return
                }
                // Condition C: Slow-shutter (200ms) Manual -> Auto recovery probe using real frame count window
                val (minNs, maxNs) = resolveEffectiveExposureRange()
                val targetSlowNs = 200_000_000L.coerceIn(minNs, maxNs)
                sb.appendLine("--- Condition C: Slow-Shutter Manual -> Auto Recovery Probe ---")
                setManualShutter(targetSlowNs)
                handler.postDelayed({
                    val manualRes = lastPreviewCaptureResult
                    val appliedNs = manualRes?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                    val manualDurNs = manualRes?.get(CaptureResult.SENSOR_FRAME_DURATION) ?: 0L
                    sb.appendLine(String.format(Locale.US, "  ManualSlow: target=%.1fms applied=%.1fms frameDur=%.1fms", targetSlowNs / 1e6, appliedNs / 1e6, manualDurNs / 1e6))
                    setManualShutter(null)
                    // Wait 300ms for Auto pipeline to switch back, then measure real frames over a fresh 500ms window
                    handler.postDelayed({
                        val framesAtWinStart = previewFrameCount
                        val winStartMs = System.currentTimeMillis()
                        handler.postDelayed({
                            val winMs = (System.currentTimeMillis() - winStartMs).coerceAtLeast(1L)
                            val winFrames = (previewFrameCount - framesAtWinStart).coerceAtLeast(0L)
                            val recFps = winFrames * 1000.0 / winMs.toDouble()
                            val recRes = lastPreviewCaptureResult
                            val recDurMs = (recRes?.get(CaptureResult.SENSOR_FRAME_DURATION) ?: 0L) / 1e6
                            val latch = autoPreviewFps >= 15.0 && recFps < autoPreviewFps * 0.55
                            if (latch) warnings.add("LOW_FPS_LATCH")
                            sb.appendLine(String.format(Locale.US, "  AutoRecovery: baseFps=%.1f recoveredFps=%.1f (winFrames=%d/%dms) frameDur=%.1fms lowFpsLatch=%s", autoPreviewFps, recFps, winFrames, winMs, recDurMs, latch))

                            // Condition D: HDR -EV manual bracket obedience & logical/physical bit-depth audit
                            sb.appendLine("--- Condition D: HDR -EV Bracket Obedience & Bit-Depth Audit ---")
                            val logWhite = activeChars?.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL)
                            val physWhite = stillChars.get(CameraCharacteristics.SENSOR_INFO_WHITE_LEVEL)
                            val bitDepthMismatch = logWhite != null && physWhite != null && logWhite != physWhite
                            sb.appendLine("  WhiteLevel: logical=$logWhite physical=$physWhite mismatch=$bitDepthMismatch")
                            val baseResD = lastPreviewCaptureResult
                            val basePhysD = baseResD?.let { resolvePhysicalCaptureResult(it, physId) }
                            val baseExpD = (basePhysD?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                                ?: baseResD?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                                ?: lastAeExposureNs).coerceAtLeast(1_000_000L)
                            val baseIsoD = (basePhysD?.get(CaptureResult.SENSOR_SENSITIVITY)
                                ?: baseResD?.get(CaptureResult.SENSOR_SENSITIVITY)
                                ?: lastAeIso).coerceAtLeast(50)
                            val baseBoostD = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                                (basePhysD?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                                    ?: baseResD?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                                    ?: 100).coerceIn(100, 1600)
                            } else 100
                            val (reqExpD, reqIsoD, reqBoostD) = computeBracketExposureSpec(
                                baseExpD, baseIsoD, -3, stillChars, baseBoostD, null,
                            )
                            val reqProdD = (reqExpD.toDouble() / 1e9) * reqIsoD.toDouble() * (reqBoostD.toDouble() / 100.0)
                            setManualShutter(reqExpD)
                            setManualIso((reqIsoD.toDouble() * (reqBoostD / 100.0)).roundToInt().coerceAtLeast(10))
                            handler.postDelayed({
                                val actResD = lastPreviewCaptureResult
                                val actPhysD = actResD?.let { resolvePhysicalCaptureResult(it, physId) }
                                val actExpD = actPhysD?.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                                    ?: actResD?.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                                val actIsoD = actPhysD?.get(CaptureResult.SENSOR_SENSITIVITY)
                                    ?: actResD?.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
                                val actBoostD = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                                    (actPhysD?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                                        ?: actResD?.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                                        ?: 100).coerceIn(100, 1600)
                                } else 100
                                val actProdD = (actExpD.toDouble() / 1e9) * actIsoD.toDouble() * (actBoostD.toDouble() / 100.0)
                                val ratioD = if (reqProdD > 1e-9 && actProdD > 1e-9) actProdD / reqProdD else 1.0
                                val clampedMinusEv = actExpD > 0L && actIsoD > 0 && ratioD > 1.45
                                if (clampedMinusEv) warnings.add("HDR_MINUS_EV_CLAMPED")
                                sb.appendLine(String.format(Locale.US, "  Minus3EvProbe: req=(%.2fms, ISO %d, boost %d) act=(%.2fms, ISO %d, boost %d) act/req=%.2fx clamped=%s", reqExpD / 1e6, reqIsoD, reqBoostD, actExpD / 1e6, actIsoD, actBoostD, ratioD, clampedMinusEv))
                                setManualShutter(null)
                                setManualIso(null)
                                emitFinal(true, appliedNs, recFps, latch)
                            }, 320L)
                        }, 500L)
                    }, 300L)
                }, 480L)
            }

            fun completeProbe(err: String?) {
                if (!done.compareAndSet(false, true)) return
                onDemandCaptureWaiting.set(false)
                stillRdr.setOnImageAvailableListener({ r ->
                    handleStillReaderImage(r)
                }, subPreviewHandler ?: handler)
                capturingNow.set(false)
                cameraHandler?.post { updateRepeatingPreview(triggerAf = false) }

                val img = probeImage.getAndSet(null)
                val stillRes = probeResult.getAndSet(null)
                if (err != null || img == null || stillRes == null) {
                    try { img?.close() } catch (_: Exception) {}
                    finishWithManualCheck(
                        ok = false,
                        err = err ?: "Missing probe capture frame",
                        wbR = 1.0, wbB = 1.0, evBias = 0.0, hiBias = 0.0, shBias = 0.0,
                        stillIso = 0, stillExpNs = 0L, halLagMs = -1.0, dngReadyMs = -1.0,
                        exifComplete = false, hasGps = false, lowLightWarning = false, isoClamped = false,
                    )
                    return
                }

                var wbR = 1.0; var wbB = 1.0; var evBias = 0.0; var hiBias = 0.0; var shBias = 0.0
                var stillIso = 0; var stillExpNs = 0L
                var halLagMs = -1.0; var dngReadyMs = -1.0
                var exifComplete = false; var hasGps = false
                var lowLightWarning = false; var isoClamped = false
                var probeOk = true
                var probeErr: String? = null

                try {
                    sb.appendLine("--- Condition B: Still Auto CaptureResult ---")
                    appendCaptureResultDiag(sb, stillRes, physId)

                    val rawPhysRes: CaptureResult? = if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        stillRes.physicalCameraTotalResults[physId]
                    } else if (physId != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        @Suppress("DEPRECATION")
                        stillRes.physicalCameraResults[physId]
                    } else null
                    val physNeutral = rawPhysRes?.get(CaptureResult.SENSOR_NEUTRAL_COLOR_POINT)
                    val physNeutralValid = physNeutral != null && physNeutral.size == 3 &&
                        physNeutral.all { it.denominator != 0 && it.toDouble() > 1e-4 && it.toDouble().isFinite() }
                    val physHasCoreExif = rawPhysRes != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) != null &&
                        rawPhysRes.get(CaptureResult.SENSOR_SENSITIVITY) != null &&
                        rawPhysRes.get(CaptureResult.LENS_FOCAL_LENGTH) != null &&
                        rawPhysRes.get(CaptureResult.LENS_APERTURE) != null
                    val dngResult: CaptureResult = if (rawPhysRes != null && physNeutralValid && physHasCoreExif) rawPhysRes else stillRes
                    sb.appendLine("DngCreator result source: ${if (dngResult === rawPhysRes) "physical($physId)" else "logical"}")

                    stillIso = dngResult.get(CaptureResult.SENSOR_SENSITIVITY)
                        ?: stillRes.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0
                    stillExpNs = dngResult.get(CaptureResult.SENSOR_EXPOSURE_TIME)
                        ?: stillRes.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L
                    val stillBoost = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        dngResult.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST)
                            ?: stillRes.get(CaptureResult.CONTROL_POST_RAW_SENSITIVITY_BOOST) ?: 100
                    } else 100
                    isoClamped = previewIso > 0 && stillIso > 0 && stillIso < (previewIso * 0.85).toInt()
                    if (isoClamped) warnings.add("ISO_CLAMPED(${previewIso}->${stillIso})")

                    fun msDiff(a: Long, b: Long): String =
                        if (a > 0L && b > 0L) String.format(Locale.US, "%.1fms", (b - a) / 1_000_000.0) else "n/a"
                    val tReadyNs = max(tResultDoneNs.get(), tImageAvailNs.get())
                    halLagMs = if (tSubmitNs.get() > 0L && tCaptureStartedNs.get() > 0L) {
                        (tCaptureStartedNs.get() - tSubmitNs.get()) / 1_000_000.0
                    } else -1.0

                    if (activeSupportsRaw && img.format == ImageFormat.RAW_SENSOR) {
                        val (stillRawCorrupt, stillRawDiag) = inspectRawImageCorruption(img)
                        sb.appendLine("--- Still RAW Buffer Integrity ---")
                        sb.appendLine("  $stillRawDiag")
                        if (stillRawCorrupt) {
                            rawCorruptDetected = true
                            if (!warnings.contains("RAW_CORRUPT")) warnings.add("RAW_CORRUPT")
                        }
                        sb.appendLine("--- Center 50% RAW Bayer Stats ---")
                        appendRawCenterStats(sb, img, stillChars, dngResult)

                        val tmpDng = File(activity.cacheDir, "pm_calib_probe_${System.currentTimeMillis()}.dng")
                        try {
                            val tDngStartNs = System.nanoTime()
                            val loc = getLastKnownLocationSafe()
                            val dng = DngCreator(stillChars, dngResult)
                            dng.setOrientation(sensorOrientToExif(computeCaptureOrientationDeg()))
                            dng.setDescription("Photon Meteor RAW")
                            loc?.let { dng.setLocation(it) }
                            FileOutputStream(tmpDng).use { fos -> dng.writeImage(fos, img) }
                            dng.close()
                            val tDngWriteDoneNs = System.nanoTime()
                            ensureDngExifMetadataInPlace(
                                dngFile = tmpDng,
                                chars = stillChars,
                                primaryResult = dngResult,
                                fallbackResult = stillRes,
                            )
                            val tExifDoneNs = System.nanoTime()
                            dngReadyMs = if (tSubmitNs.get() > 0L) (tExifDoneNs - tSubmitNs.get()) / 1_000_000.0 else -1.0

                            val prevFrameDurNs = previewRes?.get(CaptureResult.SENSOR_FRAME_DURATION)
                            val stillFrameDurNs = stillRes.get(CaptureResult.SENSOR_FRAME_DURATION)
                            sb.appendLine("--- Capture Latency Breakdown (Auto Still Probe) ---")
                            sb.appendLine("  T_submit->onCaptureStarted (HAL Shutter Lag): ${msDiff(tSubmitNs.get(), tCaptureStartedNs.get())}")
                            sb.appendLine("  T_started->onCaptureCompleted: ${msDiff(tCaptureStartedNs.get(), tResultDoneNs.get())} | T_started->onImageAvailable: ${msDiff(tCaptureStartedNs.get(), tImageAvailNs.get())}")
                            sb.appendLine("  T_submit->HardwareReady: ${msDiff(tSubmitNs.get(), tReadyNs)} | T_dngWrite: ${msDiff(tDngStartNs, tDngWriteDoneNs)} | T_exifPatch: ${msDiff(tDngWriteDoneNs, tExifDoneNs)} | DngBytes: ${tmpDng.length()}")
                            sb.appendLine("  T_submit->DngReady: ${msDiff(tSubmitNs.get(), tExifDoneNs)} | ProbePreWait: ${msDiff(tProbeStartNs, tSubmitNs.get())} | PreviewFrameDur: ${prevFrameDurNs?.let { String.format(Locale.US, "%.1fms", it / 1e6) } ?: "n/a"} | StillFrameDur: ${stillFrameDurNs?.let { String.format(Locale.US, "%.1fms", it / 1e6) } ?: "n/a"}")
                            apiMetaDiag = appendCamera2OpticalAndSensorApiDiag(sb, stillChars, dngResult, tmpDng)
                            sb.appendLine("--- DNG IFD0 Tags (as written by DngCreator) ---")
                            appendDngIfd0Tags(sb, tmpDng)

                            val exif = ExifInterface(tmpDng.absolutePath)
                            val ll = FloatArray(2)
                            hasGps = exif.getLatLong(ll)
                            val expAttr = exif.getAttribute(ExifInterface.TAG_EXPOSURE_TIME)
                            val isoAttr = exif.getAttribute("ISOSpeedRatings") ?: exif.getAttribute("PhotographicSensitivity")
                            val fAttr = exif.getAttribute(ExifInterface.TAG_F_NUMBER)
                            val flAttr = exif.getAttribute(ExifInterface.TAG_FOCAL_LENGTH)
                            exifComplete = !expAttr.isNullOrBlank() && !isoAttr.isNullOrBlank() && !fAttr.isNullOrBlank() && !flAttr.isNullOrBlank()
                            if (!exifComplete) warnings.add("EXIF_INCOMPLETE")

                            sb.appendLine("--- DNG EXIF & GPS Verification ---")
                            sb.appendLine("  Make=${exif.getAttribute(ExifInterface.TAG_MAKE)} Model=${exif.getAttribute(ExifInterface.TAG_MODEL)} Orient=${exif.getAttribute(ExifInterface.TAG_ORIENTATION)} DateTime=${exif.getAttribute(ExifInterface.TAG_DATETIME)}")
                            sb.appendLine("  Exp=$expAttr ISO=$isoAttr FNum=$fAttr Focal=$flAttr GPS=${if (hasGps) "${ll[0]}, ${ll[1]}" else "none"} (locFix=${loc != null})")
                            val aligned = resolvePreviewAlignedAsShotNeutral(dngResult, lastPreviewNeutral, lastPreviewAwbGains)
                            sb.appendLine("  resolvePreviewAlignedAsShotNeutral => ${aligned?.joinToString(", ") { String.format(Locale.US, "%.5f", it) } ?: "null (no patch)"}")
                        } finally {
                            try { tmpDng.delete() } catch (_: Exception) {}
                        }

                        val (ccm, ccmSrc) = extractLinearSrgbCcm(previewRes, stillRes, stillChars)
                        val prevPct = previewSnap?.let { computePreviewCenterPercentiles(it) }
                        val rawPct = computeRawCenterPercentiles(img, stillChars, dngResult, ccm)
                        if (prevPct != null && rawPct != null) {
                            lowLightWarning = prevPct[1] < 0.02 || rawPct[1] < 0.012
                            if (lowLightWarning) warnings.add("LOW_LIGHT_NOISY")
                            val expEq = if (previewIso > 0 && stillIso > 0 && previewExpNs > 0L && stillExpNs > 0L) {
                                (previewExpNs.toDouble() * previewIso.toDouble() * previewBoost.toDouble()) /
                                    (stillExpNs.toDouble() * stillIso.toDouble() * stillBoost.toDouble())
                            } else 1.0
                            val tonemapInvConsistent = previewSnap.usedTonemapInverse == (lastPreviewTonemapRemapU8 != null)
                            val rawP50Eq = (rawPct[1] * expEq.coerceIn(0.25, 4.0)).coerceIn(1e-5, 1.0)
                            if (prevPct[1] > 0.60 || rawP50Eq > 0.60) warnings.add("CALIB_OVEREXPOSED")
                            if (prevPct[1] < 0.03 || rawP50Eq < 0.02) warnings.add("CALIB_UNDEREXPOSED")
                            if (rawPct[7] < 0.65 || prevPct[5] < 0.65) warnings.add("CALIB_LOW_MIDVALID")
                            if (!tonemapInvConsistent) warnings.add("CALIB_TONEMAP_MISMATCH")
                            val biases = solveSafeCalibrationBiases(
                                prevPct = prevPct,
                                rawPct = rawPct,
                                hasCcm = ccm != null,
                                lowLightWarning = lowLightWarning,
                                isoClamped = isoClamped,
                                expEquivRatio = expEq,
                                tonemapInvConsistent = tonemapInvConsistent,
                            )
                            wbR = biases[0]; wbB = biases[1]; evBias = biases[2]; hiBias = biases[3]; shBias = biases[4]
                            sb.appendLine("--- Same-Space WB & Tone Calibration Math (CCM=$ccmSrc) ---")
                            sb.appendLine(String.format(Locale.US, "  RAW CamRGB(WB): R/G=%.4f B/G=%.4f -> LinearSRGB: R/G=%.4f B/G=%.4f (midValid=%.0f%%)", rawPct[5], rawPct[6], rawPct[3], rawPct[4], rawPct[7] * 100.0))
                            sb.appendLine(String.format(Locale.US, "  Preview LinearSRGB: R/G=%.4f B/G=%.4f (midValid=%.0f%%) | ExpEquivRatio=%.3f", prevPct[3], prevPct[4], prevPct[5] * 100.0, expEq))
                            sb.appendLine(String.format(Locale.US, "  P50: raw=%.4f (eq=%.4f) prev=%.4f | Solved: wbR=%.3f wbB=%.3f ev=%+.2f hi=%+.2f sh=%+.2f", rawPct[1], (rawPct[1] * expEq).coerceIn(1e-5, 1.0), prevPct[1], wbR, wbB, evBias, hiBias, shBias))
                        } else {
                            warnings.add("NO_PREVIEW_YUV_PAIR")
                            sb.appendLine("--- Same-Space WB & Tone Calibration Math ---")
                            sb.appendLine("  unavailable (prevPct=${prevPct != null}, rawPct=${rawPct != null})")
                        }
                    } else {
                        warnings.add("NON_RAW_LENS")
                        exifComplete = true
                        var jpgExifOri = -1
                        if (img.format == ImageFormat.JPEG) {
                            val tmpJpg = File(activity.cacheDir, "pm_calib_probe_${System.currentTimeMillis()}.jpg")
                            try {
                                val jBuf = img.planes[0].buffer.duplicate()
                                val jBytes = ByteArray(jBuf.remaining())
                                jBuf.get(jBytes)
                                FileOutputStream(tmpJpg).use { it.write(jBytes) }
                                jpgExifOri = ExifInterface(tmpJpg.absolutePath).getAttributeInt(
                                    ExifInterface.TAG_ORIENTATION,
                                    ExifInterface.ORIENTATION_UNDEFINED,
                                )
                            } catch (_: Exception) {
                            } finally {
                                try { tmpJpg.delete() } catch (_: Exception) {}
                            }
                        }
                        sb.appendLine("--- Still Capture Format (Non-RAW) ---")
                        sb.appendLine("  Format=${img.format} Size=${img.width}x${img.height} ExifOrientation=$jpgExifOri CaptureOrientDeg=${computeCaptureOrientationDeg()} ExpNs=$stillExpNs ISO=$stillIso HAL_Lag=${msDiff(tSubmitNs.get(), tCaptureStartedNs.get())} Ready=${msDiff(tSubmitNs.get(), tReadyNs)}")
                    }
                    if (previewSnap != null) {
                        sb.appendLine("--- Center 50% Preview YUV->sRGB Linear Stats (TonemapInv=${previewSnap.usedTonemapInverse}) ---")
                        appendPreviewCenterStats(sb, previewSnap)
                    } else {
                        sb.appendLine("--- Center 50% Preview Stats ---")
                        sb.appendLine("  unavailable (SubPreviewFallback=$subPreviewDisabledByFallback)")
                    }
                } catch (e: Throwable) {
                    probeOk = false
                    probeErr = e.message ?: e.toString()
                    sb.appendLine("PROBE_EXCEPTION: $probeErr")
                } finally {
                    try { img.close() } catch (_: Exception) {}
                }

                finishWithManualCheck(
                    ok = probeOk,
                    err = probeErr,
                    wbR = wbR, wbB = wbB, evBias = evBias, hiBias = hiBias, shBias = shBias,
                    stillIso = stillIso, stillExpNs = stillExpNs, halLagMs = halLagMs, dngReadyMs = dngReadyMs,
                    exifComplete = exifComplete, hasGps = hasGps, lowLightWarning = lowLightWarning, isoClamped = isoClamped,
                )
            }

            val watchdog = Runnable { completeProbe("Probe capture timed out") }
            handler.postDelayed(watchdog, 4500L)

            onDemandCaptureWaiting.set(true)
            stillRdr.setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                if (done.get() || tCaptureStartedNs.get() == 0L) {
                    img.close()
                    return@setOnImageAvailableListener
                }
                tImageAvailNs.set(System.nanoTime())
                probeImage.getAndSet(img)?.close()
                if (probeResult.get() != null) {
                    handler.removeCallbacks(watchdog)
                    completeProbe(null)
                }
            }, handler)

            try {
                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
                req.addTarget(stillRdr.surface)
                applyExposureAndAfToBuilder(req, lockForStillCapture = true)
                applyCamera2OpticalAndStatsRequests(req, activeStillChars ?: activeChars, activeSupportsRaw)
                if (activeSupportsRaw) {
                    try { req.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.COLOR_CORRECTION_ABERRATION_MODE, CameraMetadata.COLOR_CORRECTION_ABERRATION_MODE_OFF) } catch (_: Exception) {}
                    try { req.set(CaptureRequest.HOT_PIXEL_MODE, CameraMetadata.HOT_PIXEL_MODE_FAST) } catch (_: Exception) {}
                }
                tSubmitNs.set(System.nanoTime())
                session.capture(req.build(), object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureStarted(s: CameraCaptureSession, r: CaptureRequest, ts: Long, fn: Long) {
                        tCaptureStartedNs.set(System.nanoTime())
                    }
                    override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, cr: TotalCaptureResult) {
                        tResultDoneNs.set(System.nanoTime())
                        probeResult.set(cr)
                        if (probeImage.get() != null) {
                            handler.removeCallbacks(watchdog)
                            completeProbe(null)
                        }
                    }
                    override fun onCaptureFailed(s: CameraCaptureSession, r: CaptureRequest, f: android.hardware.camera2.CaptureFailure) {
                        handler.removeCallbacks(watchdog)
                        completeProbe("CaptureFailed reason=${f.reason}")
                    }
                }, handler)
            } catch (e: Throwable) {
                handler.removeCallbacks(watchdog)
                completeProbe(e.message ?: e.toString())
            }
        }
        handler.post { executeProbe() }
    }
}
