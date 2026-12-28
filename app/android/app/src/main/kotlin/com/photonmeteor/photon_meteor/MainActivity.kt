package com.photonmeteor.photon_meteor

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import android.provider.Settings
import android.content.ContentUris
import android.content.ContentValues
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.ImageDecoder
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.content.Context
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.ext.SdkExtensions
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.view.KeyEvent
import android.view.WindowManager
import android.webkit.MimeTypeMap
import androidx.core.view.WindowCompat
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream

class MainActivity : FlutterActivity() {
    companion object {
        private const val SHARE_CHANNEL = "com.photonmeteor/share"
        private const val STORAGE_CHANNEL = "com.photonmeteor/storage"
        private const val CAMERA_CHANNEL = "com.photonmeteor/camera"
        private const val EXPORT_SERVICE_CHANNEL = "com.photonmeteor/export_service"
        private const val UPDATE_CHANNEL = "com.photonmeteor/update"
        private const val REQ_PICK_PHOTOS = 9101
        private const val REQ_CAMERA_PERMS = 9102
        private const val REQ_NOTIF_PERM = 9103
        private const val REQ_MEDIA_READ_PERM = 9104
        private const val REQ_DELETE_MEDIA = 9105
        private const val REQ_WRITE_SETTINGS = 9106
        private const val ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES"
        private const val EXTRA_PICK_IMAGES_MAX = "android.provider.extra.PICK_IMAGES_MAX"
        private const val ACTION_OPEN_CAMERA = "com.photonmeteor.photon_meteor.ACTION_OPEN_CAMERA"
    }

    private var shareChannel: MethodChannel? = null
    private val pendingSharedUris = mutableListOf<String>()
    private var pendingOpenCamera: Boolean = false
    private var pendingPickPhotosResult: MethodChannel.Result? = null
    private var pendingCameraPermResult: MethodChannel.Result? = null
    private var pendingNotifPermResult: MethodChannel.Result? = null
    private var pendingMediaReadPermResult: MethodChannel.Result? = null
    private var pendingDeleteMediaResult: MethodChannel.Result? = null
    private val pendingDeleteMediaAlreadyDeleted = mutableListOf<String>()
    private val pendingDeleteMediaPromptedOriginals = mutableListOf<String>()
    private var cameraController: PhotonCameraController? = null
    private var cameraChannel: MethodChannel? = null
    @Volatile private var volumeShutterEnabled: Boolean = false
    @Volatile private var volumeKeyArmed: Boolean = false
    private var pendingWriteSettingsResult: MethodChannel.Result? = null
    private var savedWindowBrightness: Float = WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
    private var savedSystemBrightness: Int = -1
    private var savedSystemBrightnessMode: Int = -1
    private var screenFillLightBrightnessActive: Boolean = false

    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.statusBarColor = Color.TRANSPARENT
        window.navigationBarColor = Color.TRANSPARENT
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            window.isNavigationBarContrastEnforced = false
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        super.onCreate(savedInstanceState)
        if ((intent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0) {
            if (isOpenCameraIntent(intent)) {
                pendingOpenCamera = true
            }
            extractSharedUris(intent)?.let { uris ->
                pendingSharedUris.addAll(uris)
            }
        }
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)

        val channel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, SHARE_CHANNEL)
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "getInitialSharedUris" -> {
                    val snapshot = pendingSharedUris.toList()
                    pendingSharedUris.clear()
                    result.success(snapshot)
                }
                "consumeInitialOpenCamera" -> {
                    val open = pendingOpenCamera
                    pendingOpenCamera = false
                    result.success(open)
                }
                else -> result.notImplemented()
            }
        }
        shareChannel = channel

        val storage = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, STORAGE_CHANNEL)
        storage.setMethodCallHandler { call, result ->
            when (call.method) {
                "saveToPictures" -> {
                    val tempPath = call.argument<String>("tempPath")
                    val fileName = call.argument<String>("fileName")
                    val mimeType = call.argument<String>("mimeType") ?: "image/jpeg"
                    val subDir = call.argument<String>("subDir")
                    val dateTakenMs = (call.argument<Number>("dateTakenMs"))?.toLong()?.takeIf { it > 0L }
                    if (tempPath.isNullOrEmpty() || fileName.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing tempPath or fileName", null)
                        return@setMethodCallHandler
                    }
                    val mainHandler = Handler(Looper.getMainLooper())
                    Thread {
                        try {
                            val saved = saveToPicturesPhotonMeteor(tempPath, fileName, mimeType, subDir, dateTakenMs)
                            mainHandler.post { result.success(saved) }
                        } catch (e: Exception) {
                            mainHandler.post {
                                result.error("SAVE_ERROR", e.message ?: e.toString(), null)
                            }
                        }
                    }.start()
                }
                "materializeContentUri" -> {
                    val uriStr = call.argument<String>("uri")
                    val destPath = call.argument<String>("destPath")
                    if (uriStr.isNullOrEmpty() || destPath.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing uri or destPath", null)
                        return@setMethodCallHandler
                    }
                    try {
                        val resolved = materializeUri(uriStr, destPath)
                        result.success(resolved)
                    } catch (e: Exception) {
                        result.error("ORIGINAL_MISSING", e.message, null)
                    }
                }
                "decodeHeicToPng" -> {
                    val srcPath = call.argument<String>("srcPath")
                    val destPath = call.argument<String>("destPath")
                    if (srcPath.isNullOrEmpty() || destPath.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing srcPath or destPath", null)
                        return@setMethodCallHandler
                    }
                    Thread {
                        try {
                            decodeHeicFileToPng(srcPath, destPath)
                            runOnUiThread { result.success(destPath) }
                        } catch (e: Exception) {
                            runOnUiThread { result.error("HEIC_DECODE_ERROR", e.message, null) }
                        }
                    }.start()
                }
                "checkUriExists" -> {
                    val uriStr = call.argument<String>("uri")
                    if (uriStr.isNullOrEmpty()) {
                        result.success(false)
                    } else {
                        result.success(checkUriReadable(uriStr))
                    }
                }
                "getUriDisplayName" -> {
                    val uriStr = call.argument<String>("uri")
                    if (uriStr.isNullOrEmpty()) {
                        result.success(null)
                    } else {
                        result.success(resolveUriDisplayName(uriStr))
                    }
                }
                "getUriRelativePath" -> {
                    val uriStr = call.argument<String>("uri")
                    if (uriStr.isNullOrEmpty()) {
                        result.success(null)
                    } else {
                        result.success(resolveUriRelativePath(uriStr))
                    }
                }
                "resolveCanonicalPmCameraUri" -> {
                    val displayName = call.argument<String>("displayName")
                    if (displayName.isNullOrBlank()) {
                        result.success(null)
                    } else {
                        val resolved = resolveMediaStoreUriForFilePath("Pictures/Photon Meteor/PMCamera/$displayName")
                        result.success(resolved?.toString())
                    }
                }
                "pickPhotos" -> {
                    launchAndroidPhotoPicker(result)
                }
                "pickDocuments" -> {
                    launchAndroidDocumentPicker(result)
                }
                "ensureMediaReadPermission" -> {
                    requestMediaReadPermission(result)
                }
                "scanPmCameraPhotos" -> {
                    Thread {
                        val uris = scanPmCameraMediaStoreUris()
                        runOnUiThread { result.success(uris) }
                    }.start()
                }
                "savePmdngToPmCamera" -> {
                    val srcPath = call.argument<String>("srcPath")
                    val displayName = call.argument<String>("displayName")
                    if (srcPath.isNullOrEmpty() || displayName.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing srcPath or displayName", null)
                        return@setMethodCallHandler
                    }
                    Thread {
                        try {
                            val saved = savePmdngToDocumentsPmCamera(File(srcPath), displayName)
                            runOnUiThread { result.success(saved) }
                        } catch (e: Exception) {
                            runOnUiThread {
                                result.error("SAVE_ERROR", e.message ?: e.toString(), null)
                            }
                        }
                    }.start()
                }
                "savePresetToDownloads" -> {
                    val fileName = call.argument<String>("fileName")
                    val content = call.argument<String>("content")
                    if (fileName.isNullOrEmpty() || content == null) {
                        result.error("ARG_ERROR", "Missing fileName or content", null)
                        return@setMethodCallHandler
                    }
                    Thread {
                        try {
                            val saved = savePresetToDownloads(fileName, content)
                            runOnUiThread { result.success(saved) }
                        } catch (e: Exception) {
                            runOnUiThread {
                                result.error("SAVE_ERROR", e.message ?: e.toString(), null)
                            }
                        }
                    }.start()
                }
                "deleteMediaUri" -> {
                    val uriStr = call.argument<String>("uri")
                    if (uriStr.isNullOrEmpty()) {
                        result.success(false)
                    } else {
                        handleDeleteMediaUris(listOf(uriStr), singleBoolResult = result)
                    }
                }
                "deleteMediaUris" -> {
                    val rawList = call.argument<List<*>>("uris")
                        ?.mapNotNull { it?.toString()?.trim() }
                        ?.filter { it.isNotEmpty() }
                        ?: emptyList()
                    if (rawList.isEmpty()) {
                        result.success(emptyList<String>())
                    } else {
                        handleDeleteMediaUris(rawList, listResult = result)
                    }
                }
                "savePmreProject" -> {
                    val fileName = call.argument<String>("fileName")
                    val content = call.argument<String>("content")
                    if (fileName.isNullOrEmpty() || content == null) {
                        result.error("ARG_ERROR", "Missing fileName or content", null)
                        return@setMethodCallHandler
                    }
                    Thread {
                        try {
                            val saved = savePmreToDocuments(fileName, content)
                            runOnUiThread { result.success(saved) }
                        } catch (e: Exception) {
                            runOnUiThread {
                                result.error("SAVE_PMRE_ERROR", e.message ?: e.toString(), null)
                            }
                        }
                    }.start()
                }
                "scanPmreProjects" -> {
                    Thread {
                        try {
                            val list = scanPmreFromDocuments()
                            runOnUiThread { result.success(list) }
                        } catch (e: Exception) {
                            runOnUiThread { result.success(emptyList<Map<String, Any>>()) }
                        }
                    }.start()
                }
                "deletePmreProject" -> {
                    val fileName = call.argument<String>("fileName")
                    if (fileName.isNullOrEmpty()) {
                        result.success(false)
                        return@setMethodCallHandler
                    }
                    Thread {
                        val deleted = deletePmreFromDocuments(fileName)
                        runOnUiThread { result.success(deleted) }
                    }.start()
                }
                else -> result.notImplemented()
            }
        }

        val camChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, CAMERA_CHANNEL)
        cameraChannel = camChannel
        val controller = PhotonCameraController(this, flutterEngine.renderer, camChannel)
        cameraController = controller
        camChannel.setMethodCallHandler { call, result ->
            when (call.method) {
                "requestPermissions" -> {
                    val wantLocation = call.argument<Boolean>("includeLocation") ?: false
                    requestCameraPermissions(wantLocation, result)
                }
                "openCamera" -> {
                    val lensId = call.argument<String>("lensId")
                    controller.openCamera(lensId, result)
                }
                "switchLens" -> {
                    val lensId = call.argument<String>("lensId")
                    controller.openCamera(lensId, result)
                }
                "closeCamera" -> {
                    val expectedGen = (call.argument<Number>("expectedGeneration"))?.toLong()
                    controller.closeCamera(result, expectedGen)
                }
                "setExposureCompensation" -> {
                    val steps = call.argument<Int>("steps") ?: 0
                    controller.setExposureCompensation(steps)
                    result.success(true)
                }
                "setManualShutter" -> {
                    val ns = (call.argument<Number>("exposureNs"))?.toLong()
                    controller.setManualShutter(ns)
                    result.success(true)
                }
                "setManualIso" -> {
                    val iso = (call.argument<Number>("iso"))?.toInt()
                    controller.setManualIso(iso)
                    result.success(true)
                }
                "tapFocusMeter" -> {
                    val nx = call.argument<Double>("nx") ?: 0.5
                    val ny = call.argument<Double>("ny") ?: 0.5
                    controller.tapFocusMeter(nx, ny)
                    result.success(true)
                }
                "longPressLockAfAe" -> {
                    val nx = call.argument<Double>("nx") ?: 0.5
                    val ny = call.argument<Double>("ny") ?: 0.5
                    controller.longPressLockAfAe(nx, ny)
                    result.success(true)
                }
                "setSplitAeRegion" -> {
                    val nx = call.argument<Double>("nx") ?: 0.5
                    val ny = call.argument<Double>("ny") ?: 0.5
                    val dragging = call.argument<Boolean>("dragging") ?: false
                    controller.setSplitAeRegion(nx, ny, dragging)
                    result.success(true)
                }
                "setSplitAfRegion" -> {
                    val nx = call.argument<Double>("nx") ?: 0.5
                    val ny = call.argument<Double>("ny") ?: 0.5
                    controller.setSplitAfRegion(nx, ny)
                    result.success(true)
                }
                "startFlashPrepare" -> {
                    val afNx = call.argument<Double>("afNx")
                    val afNy = call.argument<Double>("afNy")
                    val aeNx = call.argument<Double>("aeNx")
                    val aeNy = call.argument<Double>("aeNy")
                    val triggerAf = call.argument<Boolean>("triggerAf") ?: true
                    controller.startFlashPrepare(afNx, afNy, aeNx, aeNy, triggerAf, result)
                }
                "cancelFlashMode" -> {
                    controller.cancelFlashMode()
                    result.success(true)
                }
                "unlockAfAe" -> {
                    controller.unlockAfAe()
                    result.success(true)
                }
                "capturePhoto" -> {
                    val includeGps = call.argument<Boolean>("includeGps") ?: true
                    val hdrEnabled = call.argument<Boolean>("hdrEnabled") ?: true
                    val hdrExtendStops = (call.argument<Number>("hdrExtendStops")?.toInt() ?: 6).coerceIn(1, 10)
                    controller.capturePhoto(includeGps, hdrEnabled, hdrExtendStops, result)
                }
                "syncMergedDngToMediaStore" -> {
                    val uriStr = call.argument<String>("uri") ?: ""
                    val localPath = call.argument<String>("localPath") ?: ""
                    val captureTimestampMs = (call.argument<Number>("captureTimestampMs"))?.toLong()?.takeIf { it > 0L }
                    controller.syncMergedDngToMediaStore(uriStr, localPath, result, captureTimestampMs)
                }
                "commitMergedPmdngToMediaStore" -> {
                    val localPath = call.argument<String>("localPath") ?: ""
                    val fileName = call.argument<String>("fileName") ?: ""
                    val captureTimestampMs = (call.argument<Number>("captureTimestampMs"))?.toLong()?.takeIf { it > 0L }
                    controller.commitMergedPmdngToMediaStore(localPath, fileName, result, captureTimestampMs)
                }
                "commitFallbackJpegToMediaStore" -> {
                    val localPath = call.argument<String>("localPath") ?: ""
                    val fileName = call.argument<String>("fileName") ?: ""
                    val captureTimestampMs = (call.argument<Number>("captureTimestampMs"))?.toLong()?.takeIf { it > 0L }
                    controller.commitFallbackJpegToMediaStore(localPath, fileName, result, captureTimestampMs)
                }
                "grabSubpreviewFrame" -> {
                    result.success(controller.grabSubpreviewFrame())
                }
                "listAllCameraCandidates" -> {
                    Thread {
                        val cands = controller.listAllCameraCandidates()
                        runOnUiThread { result.success(cands) }
                    }.start()
                }
                "testOpenCandidate" -> {
                    @Suppress("UNCHECKED_CAST")
                    val spec = call.arguments as? Map<String, Any?> ?: emptyMap()
                    controller.testOpenCandidate(spec, result)
                }
                "setCustomLenses" -> {
                    @Suppress("UNCHECKED_CAST")
                    val slots = call.argument<List<Map<String, Any?>>>("slots")
                        ?: call.argument<List<Map<String, Any?>>>("lenses")
                    controller.setCustomLenses(slots)
                    result.success(true)
                }
                "setSubpreviewFps" -> {
                    val fps = (call.argument<Number>("fps")?.toInt() ?: 10).coerceIn(5, 15)
                    val targetShortSide = call.argument<Number>("targetShortSide")?.toInt()
                    controller.setSubpreviewFps(fps, targetShortSide)
                    result.success(true)
                }
                "setAntibandingMode" -> {
                    val mode = call.argument<String>("mode") ?: "auto"
                    controller.setAntibandingMode(mode)
                    result.success(true)
                }
                "probeHdrBurstCapture" -> {
                    val stops = (call.argument<Number>("hdrExtendStops")?.toInt() ?: 6).coerceIn(1, 10)
                    controller.probeHdrBurstCapture(stops, result)
                }
                "runCameraDiagnostics" -> {
                    val slotLabel = call.argument<String>("slotLabel")
                    val skipSave = call.argument<Boolean>("skipSave") ?: false
                    controller.runCameraDiagnostics(slotLabel, skipSave, result)
                }
                "saveDiagnosticsReport" -> {
                    val report = call.argument<String>("report") ?: ""
                    val fileName = call.argument<String>("fileName")
                    controller.saveDiagnosticsReport(report, fileName, result)
                }
                "saveDebugBundleZip" -> {
                    val filePaths = (call.argument<List<*>>("filePaths") ?: emptyList<Any>())
                        .mapNotNull { it?.toString() }
                    val reportText = call.argument<String>("reportText") ?: ""
                    val diagJson = call.argument<String>("diagJson") ?: ""
                    val fileName = call.argument<String>("fileName")
                    controller.saveDebugBundleZip(filePaths, reportText, diagJson, fileName, result)
                }
                "calibrateCurrentLens" -> {
                    controller.calibrateCurrentLens(result)
                }
                "getCameraEnvironmentReport" -> {
                    Thread {
                        val env = controller.getCameraEnvironmentReport()
                        runOnUiThread { result.success(env) }
                    }.start()
                }
                "probeActivePreviewHealth" -> {
                    controller.probeActivePreviewHealth(result)
                }
                "probeAndCalibrateActiveLens" -> {
                    val slotLabel = call.argument<String>("slotLabel")
                    val testManual = call.argument<Boolean>("testManualShutter") ?: true
                    controller.probeAndCalibrateActiveLens(slotLabel, testManual, result)
                }
                "setVolumeShutterEnabled" -> {
                    val enabled = call.argument<Boolean>("enabled") ?: false
                    volumeShutterEnabled = enabled
                    if (!enabled) {
                        volumeKeyArmed = false
                    }
                    result.success(true)
                }
                "canWriteSystemSettings" -> {
                    val allowed = Build.VERSION.SDK_INT < Build.VERSION_CODES.M || Settings.System.canWrite(this)
                    result.success(allowed)
                }
                "requestWriteSystemSettingsPermission" -> {
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M || Settings.System.canWrite(this)) {
                        result.success(true)
                    } else {
                        try {
                            pendingWriteSettingsResult?.success(false)
                            pendingWriteSettingsResult = result
                            val intent = Intent(
                                Settings.ACTION_MANAGE_WRITE_SETTINGS,
                                Uri.parse("package:$packageName"),
                            )
                            @Suppress("DEPRECATION")
                            startActivityForResult(intent, REQ_WRITE_SETTINGS)
                        } catch (_: Exception) {
                            pendingWriteSettingsResult = null
                            result.success(false)
                        }
                    }
                }
                "setScreenFillLightBrightness" -> {
                    val restore = call.argument<Boolean>("restore") ?: false
                    val level = call.argument<Number>("level")?.toDouble()
                    if (restore || level == null || level < 0.0) {
                        restoreScreenFillLightBrightness()
                    } else {
                        applyScreenFillLightBrightness(level.coerceIn(0.0, 1.0))
                    }
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }


        val updateChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, UPDATE_CHANNEL)
        updateChannel.setMethodCallHandler { call, result ->
            when (call.method) {
                "getSystemProxy" -> {
                    try {
                        val host = System.getProperty("http.proxyHost")?.trim().orEmpty()
                        val port = System.getProperty("http.proxyPort")?.trim().orEmpty()
                        if (host.isNotEmpty() && port.isNotEmpty()) {
                            result.success("$host:$port")
                        } else {
                            val httpsHost = System.getProperty("https.proxyHost")?.trim().orEmpty()
                            val httpsPort = System.getProperty("https.proxyPort")?.trim().orEmpty()
                            if (httpsHost.isNotEmpty() && httpsPort.isNotEmpty()) {
                                result.success("$httpsHost:$httpsPort")
                            } else {
                                result.success(null)
                            }
                        }
                    } catch (_: Exception) {
                        result.success(null)
                    }
                }
                "getUpdateCacheDir" -> {
                    try {
                        val dir = File(cacheDir, "update_cache")
                        if (!dir.exists()) dir.mkdirs()
                        result.success(dir.absolutePath)
                    } catch (e: Exception) {
                        result.error("CACHE_DIR_ERROR", e.message, null)
                    }
                }
                "cleanupUpdateCache" -> {
                    try {
                        val dir = File(cacheDir, "update_cache")
                        if (dir.exists()) {
                            dir.deleteRecursively()
                        }
                        result.success(true)
                    } catch (_: Exception) {
                        result.success(false)
                    }
                }
                "openUrl" -> {
                    val url = call.argument<String>("url")?.trim()
                    if (url.isNullOrEmpty() || (!url.startsWith("https://") && !url.startsWith("http://"))) {
                        result.success(false)
                        return@setMethodCallHandler
                    }
                    try {
                        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                        }
                        startActivity(intent)
                        result.success(true)
                    } catch (_: Exception) {
                        result.success(false)
                    }
                }
                "installApk" -> {
                    val apkPath = call.argument<String>("apkPath")
                    if (apkPath.isNullOrBlank()) {
                        result.success(false)
                        return@setMethodCallHandler
                    }
                    try {
                        val apkFile = File(apkPath)
                        if (!apkFile.exists()) {
                            result.success(false)
                            return@setMethodCallHandler
                        }
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                            !packageManager.canRequestPackageInstalls()
                        ) {
                            val permIntent = Intent(
                                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                                Uri.parse("package:$packageName")
                            ).apply {
                                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                            }
                            startActivity(permIntent)
                            result.success(false)
                            return@setMethodCallHandler
                        }
                        val uri = FileProvider.getUriForFile(
                            this,
                            "$packageName.fileprovider",
                            apkFile
                        )
                        val installIntent = Intent(Intent.ACTION_VIEW).apply {
                            setDataAndType(uri, "application/vnd.android.package-archive")
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                        }
                        startActivity(installIntent)
                        result.success(true)
                    } catch (e: Exception) {
                        result.error("INSTALL_APK_ERROR", e.message ?: e.toString(), null)
                    }
                }
                else -> result.notImplemented()
            }
        }

        val exportChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, EXPORT_SERVICE_CHANNEL)
        exportChannel.setMethodCallHandler { call, result ->
            when (call.method) {
                "requestNotificationPermission" -> {
                    requestNotifPermission(result)
                }
                "updateNotification" -> {
                    val remaining = call.argument<Int>("remaining") ?: 0
                    val total = call.argument<Int>("total") ?: 0
                    val completed = call.argument<Int>("completed") ?: 0
                    val title = call.argument<String>("title") ?: "Photon Meteor"
                    val body = call.argument<String>("body") ?: ""
                    try {
                        ExportForegroundService.updateProgress(
                            this,
                            remaining,
                            title,
                            body,
                            total,
                            completed,
                        )
                        result.success(true)
                    } catch (e: Exception) {
                        result.success(false)
                    }
                }
                "stopNotification" -> {
                    ExportForegroundService.stop(this)
                    result.success(true)
                }
                "isIgnoringBatteryOptimizations" -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                        result.success(pm.isIgnoringBatteryOptimizations(packageName))
                    } else {
                        result.success(true)
                    }
                }
                "requestIgnoreBatteryOptimizations" -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                        try {
                            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                            if (!pm.isIgnoringBatteryOptimizations(packageName)) {
                                val intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                                    data = Uri.parse("package:$packageName")
                                }
                                startActivity(intent)
                            }
                            result.success(true)
                        } catch (_: Exception) {
                            result.success(false)
                        }
                    } else {
                        result.success(true)
                    }
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun requestCameraPermissions(includeLocation: Boolean, result: MethodChannel.Result) {
        val needed = mutableListOf<String>()
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            needed.add(Manifest.permission.CAMERA)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            needed.add(Manifest.permission.POST_NOTIFICATIONS)
        }
        if (includeLocation) {
            val hasFine = ContextCompat.checkSelfPermission(this, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
            val hasCoarse = ContextCompat.checkSelfPermission(this, Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
            if (!hasFine || !hasCoarse) {
                if (!hasFine) needed.add(Manifest.permission.ACCESS_FINE_LOCATION)
                if (!hasCoarse) needed.add(Manifest.permission.ACCESS_COARSE_LOCATION)
            }
        }
        if (needed.isEmpty()) {
            result.success(true)
            return
        }
        pendingCameraPermResult?.success(false)
        pendingCameraPermResult = result
        ActivityCompat.requestPermissions(this, needed.toTypedArray(), REQ_CAMERA_PERMS)
    }

    private fun requestNotifPermission(result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        ) {
            result.success(true)
            return
        }
        pendingNotifPermResult?.success(false)
        pendingNotifPermResult = result
        ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQ_NOTIF_PERM)
    }

    private fun hasMediaReadPermission(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ContextCompat.checkSelfPermission(this, Manifest.permission.READ_MEDIA_IMAGES) ==
                PackageManager.PERMISSION_GRANTED
        } else {
            ContextCompat.checkSelfPermission(this, Manifest.permission.READ_EXTERNAL_STORAGE) ==
                PackageManager.PERMISSION_GRANTED
        }
    }

    private fun requestMediaReadPermission(result: MethodChannel.Result) {
        if (hasMediaReadPermission()) {
            result.success(true)
            return
        }
        val perm = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            Manifest.permission.READ_MEDIA_IMAGES
        } else {
            Manifest.permission.READ_EXTERNAL_STORAGE
        }
        pendingMediaReadPermResult?.success(false)
        pendingMediaReadPermResult = result
        ActivityCompat.requestPermissions(this, arrayOf(perm), REQ_MEDIA_READ_PERM)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        when (requestCode) {
            REQ_CAMERA_PERMS -> {
                val granted = ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
                pendingCameraPermResult?.success(granted)
                pendingCameraPermResult = null
            }
            REQ_NOTIF_PERM -> {
                val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                    ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
                pendingNotifPermResult?.success(granted)
                pendingNotifPermResult = null
            }
            REQ_MEDIA_READ_PERM -> {
                val granted = hasMediaReadPermission()
                pendingMediaReadPermResult?.success(granted)
                pendingMediaReadPermResult = null
            }
        }
    }

    private fun applyScreenFillLightBrightness(level: Double) {
        val clamped = level.coerceIn(0.0, 1.0)
        val canWrite = Build.VERSION.SDK_INT < Build.VERSION_CODES.M || Settings.System.canWrite(this)
        if (!screenFillLightBrightnessActive) {
            savedWindowBrightness = window.attributes.screenBrightness
            if (canWrite) {
                try {
                    savedSystemBrightness = Settings.System.getInt(
                        contentResolver,
                        Settings.System.SCREEN_BRIGHTNESS,
                        -1,
                    )
                    savedSystemBrightnessMode = Settings.System.getInt(
                        contentResolver,
                        Settings.System.SCREEN_BRIGHTNESS_MODE,
                        -1,
                    )
                    if (savedSystemBrightnessMode != Settings.System.SCREEN_BRIGHTNESS_MODE_MANUAL) {
                        Settings.System.putInt(
                            contentResolver,
                            Settings.System.SCREEN_BRIGHTNESS_MODE,
                            Settings.System.SCREEN_BRIGHTNESS_MODE_MANUAL,
                        )
                    }
                } catch (_: Exception) {}
            }
            screenFillLightBrightnessActive = true
        }
        val startWin = when {
            savedWindowBrightness in 0.0f..1.0f -> savedWindowBrightness
            savedSystemBrightness in 0..255 -> savedSystemBrightness / 255.0f
            else -> 0.5f
        }
        val curWin = (startWin + (1.0f - startWin) * clamped.toFloat()).coerceIn(0.01f, 1.0f)
        try {
            window.attributes = window.attributes.apply {
                screenBrightness = curWin
            }
        } catch (_: Exception) {}
        if (canWrite) {
            try {
                val startSys = if (savedSystemBrightness in 0..255) savedSystemBrightness else 128
                val curSys = (startSys + ((255 - startSys) * clamped).toInt()).coerceIn(1, 255)
                Settings.System.putInt(
                    contentResolver,
                    Settings.System.SCREEN_BRIGHTNESS,
                    curSys,
                )
            } catch (_: Exception) {}
        }
    }

    private fun restoreScreenFillLightBrightness() {
        if (!screenFillLightBrightnessActive) return
        screenFillLightBrightnessActive = false
        try {
            window.attributes = window.attributes.apply {
                screenBrightness = savedWindowBrightness
            }
        } catch (_: Exception) {}
        val canWrite = Build.VERSION.SDK_INT < Build.VERSION_CODES.M || Settings.System.canWrite(this)
        if (canWrite) {
            try {
                if (savedSystemBrightness in 0..255) {
                    Settings.System.putInt(
                        contentResolver,
                        Settings.System.SCREEN_BRIGHTNESS,
                        savedSystemBrightness,
                    )
                }
                if (savedSystemBrightnessMode >= 0) {
                    Settings.System.putInt(
                        contentResolver,
                        Settings.System.SCREEN_BRIGHTNESS_MODE,
                        savedSystemBrightnessMode,
                    )
                }
            } catch (_: Exception) {}
        }
        savedWindowBrightness = WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
        savedSystemBrightness = -1
        savedSystemBrightnessMode = -1
    }

    override fun onPause() {
        volumeKeyArmed = false
        restoreScreenFillLightBrightness()
        super.onPause()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (volumeShutterEnabled && (keyCode == KeyEvent.KEYCODE_VOLUME_UP || keyCode == KeyEvent.KEYCODE_VOLUME_DOWN)) {
            if (event == null || event.repeatCount == 0) {
                volumeKeyArmed = true
            }
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (volumeShutterEnabled && (keyCode == KeyEvent.KEYCODE_VOLUME_UP || keyCode == KeyEvent.KEYCODE_VOLUME_DOWN)) {
            val shouldFire = volumeKeyArmed && (event == null || !event.isCanceled)
            volumeKeyArmed = false
            if (shouldFire) {
                runOnUiThread {
                    try {
                        cameraChannel?.invokeMethod("onVolumeShutterRelease", null)
                    } catch (_: Exception) {}
                }
            }
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    override fun onDestroy() {
        restoreScreenFillLightBrightness()
        cameraController?.dispose()
        cameraController = null
        super.onDestroy()
    }

    private fun savePresetToAppExternalDownloads(fileName: String, bytes: ByteArray): String {
        val baseDir = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: filesDir
        val dir = File(baseDir, "Lightplates")
        if (!dir.exists()) dir.mkdirs()
        val dst = File(dir, fileName)
        FileOutputStream(dst).use { out ->
            out.write(bytes)
            out.flush()
        }
        return dst.absolutePath
    }

    private fun savePresetToDownloads(fileName: String, content: String): String {
        val bytes = content.toByteArray(Charsets.UTF_8)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = contentResolver
            val collection = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val candidates = listOf(
                Pair("${Environment.DIRECTORY_DOWNLOADS}/Photon Meteor/Lightplates", "Download/Photon Meteor/Lightplates/$fileName"),
                Pair("${Environment.DIRECTORY_DOWNLOADS}/PhotonMeteor", "Download/PhotonMeteor/$fileName"),
                Pair(Environment.DIRECTORY_DOWNLOADS, "Download/$fileName"),
            )
            var lastError: Exception? = null
            for ((relativePath, displayDest) in candidates) {
                var itemUri: Uri? = null
                try {
                    val values = ContentValues().apply {
                        put(MediaStore.Downloads.DISPLAY_NAME, fileName)
                        put(MediaStore.Downloads.RELATIVE_PATH, relativePath)
                        put(MediaStore.Downloads.IS_PENDING, 1)
                    }
                    itemUri = resolver.insert(collection, values)
                        ?: throw IllegalStateException("Failed to create Downloads MediaStore entry for $relativePath")
                    resolver.openOutputStream(itemUri, "w")?.use { out ->
                        out.write(bytes)
                        out.flush()
                    } ?: throw IllegalStateException("Failed to open Downloads output stream")

                    val done = ContentValues().apply {
                        put(MediaStore.Downloads.IS_PENDING, 0)
                    }
                    resolver.update(itemUri, done, null, null)
                    return displayDest
                } catch (e: Exception) {
                    lastError = e
                    if (itemUri != null) {
                        try {
                            resolver.delete(itemUri, null, null)
                        } catch (_: Exception) {
                        }
                    }
                }
            }
            return try {
                savePresetToAppExternalDownloads(fileName, bytes)
            } catch (fallbackError: Exception) {
                throw lastError ?: fallbackError
            }
        } else {
            return try {
                @Suppress("DEPRECATION")
                val dir = File(
                    Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                    "Photon Meteor/Lightplates"
                )
                if (!dir.exists()) dir.mkdirs()
                val dst = File(dir, fileName)
                FileOutputStream(dst).use { out ->
                    out.write(bytes)
                    out.flush()
                }
                dst.absolutePath
            } catch (_: Exception) {
                savePresetToAppExternalDownloads(fileName, bytes)
            }
        }
    }

    private fun saveToPicturesPhotonMeteor(
        tempPath: String,
        fileName: String,
        mimeType: String,
        subDir: String? = null,
        dateTakenMs: Long? = null
    ): String {
        val explicitTakenMs = dateTakenMs?.takeIf { it > 0L }
        val srcFile = File(tempPath)
        if (!srcFile.exists()) {
            throw IllegalStateException("Temporary export file missing: $tempPath")
        }
        val cleanSub = subDir?.trim()?.trim('/', '\\')
        val relFolder = if (cleanSub.isNullOrEmpty()) {
            "Photon Meteor"
        } else {
            "Photon Meteor/$cleanSub"
        }

        val dot = fileName.lastIndexOf('.')
        val stem = if (dot > 0) fileName.substring(0, dot) else fileName
        val extWithDot = if (dot > 0) fileName.substring(dot) else ""

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = contentResolver
            val collection = MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val relPath = "${Environment.DIRECTORY_PICTURES}/$relFolder"
            val relPathSlash = "$relPath/"

            fun mediaStoreNameExists(candidate: String): Boolean {
                return try {
                    resolver.query(
                        collection,
                        arrayOf(MediaStore.Images.Media._ID),
                        "${MediaStore.Images.Media.DISPLAY_NAME} = ? AND (${MediaStore.Images.Media.RELATIVE_PATH} = ? OR ${MediaStore.Images.Media.RELATIVE_PATH} = ?)",
                        arrayOf(candidate, relPath, relPathSlash),
                        null,
                    )?.use { it.moveToFirst() } ?: false
                } catch (_: Exception) {
                    false
                }
            }

            var finalName = fileName
            var seq = 1
            while (mediaStoreNameExists(finalName) && seq < 9999) {
                finalName = "$stem ($seq)$extWithDot"
                seq++
            }

            try {
                val values = ContentValues().apply {
                    put(MediaStore.Images.Media.DISPLAY_NAME, finalName)
                    put(MediaStore.Images.Media.MIME_TYPE, mimeType)
                    put(MediaStore.Images.Media.RELATIVE_PATH, relPathSlash)
                    if (explicitTakenMs != null) {
                        put(MediaStore.Images.Media.DATE_TAKEN, explicitTakenMs)
                    }
                    put(MediaStore.Images.Media.IS_PENDING, 1)
                }
                val itemUri = resolver.insert(collection, values)
                    ?: throw IllegalStateException("Failed to create MediaStore entry")

                try {
                    resolver.openOutputStream(itemUri)?.use { out ->
                        FileInputStream(srcFile).use { input ->
                            input.copyTo(out)
                        }
                    } ?: throw IllegalStateException("Failed to open MediaStore output stream")

                    val done = ContentValues().apply {
                        put(MediaStore.Images.Media.IS_PENDING, 0)
                    }
                    resolver.update(itemUri, done, null, null)
                    if (explicitTakenMs != null) {
                        try {
                            val ts = ContentValues().apply {
                                put(MediaStore.Images.Media.DATE_TAKEN, explicitTakenMs)
                            }
                            resolver.update(itemUri, ts, null, null)
                        } catch (_: Exception) {}
                    }
                    srcFile.delete()
                    return if (cleanSub.isNullOrEmpty()) {
                        itemUri.toString()
                    } else {
                        "Pictures/$relFolder/$finalName"
                    }
                } catch (e: Exception) {
                    try {
                        resolver.delete(itemUri, null, null)
                    } catch (_: Exception) {}
                    throw e
                }
            } catch (mediaErr: Exception) {
                if (!cleanSub.isNullOrEmpty()) {
                    try {
                        val baseDir = getExternalFilesDir(Environment.DIRECTORY_PICTURES) ?: filesDir
                        val fallbackDir = File(baseDir, relFolder)
                        if (!fallbackDir.exists()) fallbackDir.mkdirs()
                        var dst = File(fallbackDir, finalName)
                        var fSeq = 1
                        while (dst.exists() && fSeq < 9999) {
                            dst = File(fallbackDir, "$stem ($fSeq)$extWithDot")
                            fSeq++
                        }
                        FileInputStream(srcFile).use { input ->
                            FileOutputStream(dst).use { out ->
                                input.copyTo(out)
                            }
                        }
                        srcFile.delete()
                        return dst.absolutePath
                    } catch (_: Exception) {}
                }
                throw mediaErr
            }
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES),
                relFolder
            )
            if (!dir.exists()) dir.mkdirs()
            var dst = File(dir, fileName)
            var seq = 1
            while (dst.exists() && seq < 9999) {
                dst = File(dir, "$stem ($seq)$extWithDot")
                seq++
            }
            FileInputStream(srcFile).use { input ->
                FileOutputStream(dst).use { out ->
                    input.copyTo(out)
                }
            }
            srcFile.delete()
            MediaScannerConnection.scanFile(this, arrayOf(dst.absolutePath), arrayOf(mimeType), null)
            return dst.absolutePath
        }
    }

    private fun tryResolveDirectReadablePath(uri: Uri): String? {
        if (uri.scheme == "file") {
            val p = uri.path
            if (!p.isNullOrBlank()) {
                val f = File(p)
                if (f.exists() && f.isFile && f.canRead() && f.length() > 0L) return f.absolutePath
            }
            return null
        }
        if (uri.scheme != "content") return null
        return try {
            contentResolver.query(
                uri,
                arrayOf(MediaStore.MediaColumns.DATA),
                null,
                null,
                null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(MediaStore.MediaColumns.DATA)
                    if (idx >= 0) {
                        val p = cursor.getString(idx)
                        if (!p.isNullOrBlank()) {
                            val f = File(p)
                            if (f.exists() && f.isFile && f.canRead() && f.length() > 0L) {
                                return f.absolutePath
                            }
                        }
                    }
                }
                null
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun materializeUri(uriStr: String, destPath: String): String {
        val uri = Uri.parse(uriStr)
        // Zero-copy fast path: when the external file is directly readable via MediaStore DATA,
        // read it in-place without duplicating tens of MB into private cache.
        tryResolveDirectReadablePath(uri)?.let { return it }
        val destFile = File(destPath)
        destFile.parentFile?.mkdirs()
        val tmpFile = File("${destPath}.${Thread.currentThread().id}.tmp")
        try {
            var copied = 0L
            contentResolver.openInputStream(uri)?.use { input ->
                FileOutputStream(tmpFile).use { out ->
                    copied = input.copyTo(out)
                    out.fd.sync()
                }
            } ?: throw IllegalStateException("Original URI cannot be opened")
            if (copied <= 0L) {
                throw IllegalStateException("Content URI returned 0 bytes")
            }
            if (destFile.exists()) {
                destFile.delete()
            }
            if (!tmpFile.renameTo(destFile)) {
                tmpFile.copyTo(destFile, overwrite = true)
                tmpFile.delete()
            }
            return destFile.absolutePath
        } catch (e: Exception) {
            tmpFile.delete()
            throw e
        }
    }

    private fun resolveUriDisplayName(uriStr: String): String? {
        return try {
            val uri = Uri.parse(uriStr)
            var name: String? = null
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) {
                        name = cursor.getString(idx)?.takeIf { it.isNotBlank() }
                    }
                }
            }
            if (name == null) {
                val seg = uri.lastPathSegment?.substringAfterLast('/')?.substringAfterLast(':')
                if (!seg.isNullOrBlank()) {
                    name = seg
                }
            }
            val currentName = name
            if (currentName != null && !currentName.contains('.')) {
                val mime = contentResolver.getType(uri)
                val ext = mime?.let { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) }
                if (!ext.isNullOrBlank()) {
                    return "$currentName.$ext"
                }
            }
            currentName
        } catch (_: Exception) {
            null
        }
    }

    private fun resolveUriRelativePath(uriStr: String): String? {
        return try {
            val uri = Uri.parse(uriStr)
            val cols = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                arrayOf(MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.DATA)
            } else {
                arrayOf(MediaStore.MediaColumns.DATA)
            }
            contentResolver.query(uri, cols, null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        val relIdx = cursor.getColumnIndex(MediaStore.MediaColumns.RELATIVE_PATH)
                        if (relIdx >= 0) {
                            val rel = cursor.getString(relIdx)
                            if (!rel.isNullOrBlank()) return rel
                        }
                    }
                    val dataIdx = cursor.getColumnIndex(MediaStore.MediaColumns.DATA)
                    if (dataIdx >= 0) {
                        val data = cursor.getString(dataIdx)
                        if (!data.isNullOrBlank()) return data
                    }
                }
            }
            uri.path
        } catch (_: Exception) {
            null
        }
    }

    private fun isPhotoPickerAvailable(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            true
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            SdkExtensions.getExtensionVersion(Build.VERSION_CODES.R) >= 2
        } else {
            false
        }
    }

    private fun launchAndroidPhotoPicker(result: MethodChannel.Result) {
        if (!isPhotoPickerAvailable()) {
            result.success(null)
            return
        }
        val intent = Intent(ACTION_PICK_IMAGES).apply {
            type = "image/*"
            val maxLimit = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                MediaStore.getPickImagesMaxLimit()
            } else {
                100
            }
            putExtra(EXTRA_PICK_IMAGES_MAX, maxLimit)
        }
        if (intent.resolveActivity(packageManager) == null) {
            result.success(null)
            return
        }
        pendingPickPhotosResult?.success(emptyList<String>())
        pendingPickPhotosResult = result
        @Suppress("DEPRECATION")
        startActivityForResult(intent, REQ_PICK_PHOTOS)
    }

    private fun launchAndroidDocumentPicker(result: MethodChannel.Result) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
            )
        }
        if (intent.resolveActivity(packageManager) == null) {
            result.success(null)
            return
        }
        pendingPickPhotosResult?.success(emptyList<String>())
        pendingPickPhotosResult = result
        @Suppress("DEPRECATION")
        startActivityForResult(intent, REQ_PICK_PHOTOS)
    }

    private fun mediaUriExists(uri: Uri): Boolean {
        return try {
            contentResolver.query(
                uri,
                arrayOf(MediaStore.MediaColumns._ID),
                null,
                null,
                null,
            )?.use { c -> c.moveToFirst() } ?: false
        } catch (_: Exception) {
            false
        }
    }

    private fun resolveMediaStoreUriForFilePath(path: String): Uri? {
        val file = File(path)
        val name = file.name
        if (name.isBlank()) return null
        val isPmCam = path.contains("PMCamera", ignoreCase = true)
        val selection = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && isPmCam) {
            "${MediaStore.MediaColumns.DISPLAY_NAME} = ? AND ${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?"
        } else {
            "${MediaStore.MediaColumns.DISPLAY_NAME} = ?"
        }
        val selectionArgs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && isPmCam) {
            arrayOf(name, "%PMCamera%")
        } else {
            arrayOf(name)
        }
        val collections = listOf(
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
            MediaStore.Files.getContentUri("external"),
        )
        for (col in collections) {
            try {
                contentResolver.query(
                    col,
                    arrayOf(MediaStore.MediaColumns._ID),
                    selection,
                    selectionArgs,
                    "${MediaStore.MediaColumns.DATE_ADDED} DESC",
                )?.use { c ->
                    val idCol = c.getColumnIndex(MediaStore.MediaColumns._ID)
                    if (idCol >= 0 && c.moveToFirst()) {
                        return ContentUris.withAppendedId(col, c.getLong(idCol))
                    }
                }
            } catch (_: Exception) {}
        }
        return null
    }

    private fun handleDeleteMediaUris(
        rawTargets: List<String>,
        listResult: MethodChannel.Result? = null,
        singleBoolResult: MethodChannel.Result? = null,
    ) {
        Thread {
            val deletedOriginals = mutableListOf<String>()
            val needConsentPairs = mutableListOf<Pair<String, Uri>>()
            for (raw in rawTargets) {
                if (raw.startsWith("content://")) {
                    val uri = try { Uri.parse(raw) } catch (_: Exception) { continue }
                    if (!mediaUriExists(uri)) {
                        deletedOriginals.add(raw)
                        continue
                    }
                    val uriStrLower = uri.toString().lowercase()
                    val isMediaCollectionUri = uriStrLower.contains("/images/") ||
                        uriStrLower.contains("/video/") ||
                        uriStrLower.contains("/audio/")
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && isMediaCollectionUri) {
                        // Request explicit Android system delete confirmation via
                        // MediaStore.createDeleteRequest for MediaStore image/video/audio URIs.
                        // Non-media MediaStore.Files URIs (e.g. `.pmdng` in Documents/PMCamera)
                        // are deleted directly via contentResolver.delete (createDeleteRequest
                        // rejects non-media file URIs on Android 11+).
                        needConsentPairs.add(raw to uri)
                    } else {
                        try {
                            val rows = contentResolver.delete(uri, null, null)
                            if (rows > 0 || !mediaUriExists(uri)) {
                                deletedOriginals.add(raw)
                            }
                        } catch (_: Exception) {
                            if (!mediaUriExists(uri)) {
                                deletedOriginals.add(raw)
                            }
                        }
                    }
                } else {
                    val f = File(raw)
                    if (!f.exists()) {
                        deletedOriginals.add(raw)
                        continue
                    }
                    val resolvedUri = resolveMediaStoreUriForFilePath(raw)
                    val resolvedIsMedia = resolvedUri?.toString()?.lowercase()?.let {
                        it.contains("/images/") || it.contains("/video/") || it.contains("/audio/")
                    } == true
                    if (resolvedUri != null && resolvedIsMedia && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        needConsentPairs.add(raw to resolvedUri)
                        continue
                    }
                    val directDeleted = try {
                        f.delete() || !f.exists()
                    } catch (_: Exception) {
                        false
                    }
                    if (directDeleted) {
                        deletedOriginals.add(raw)
                        continue
                    }
                    if (resolvedUri != null) {
                        try {
                            val rows = contentResolver.delete(resolvedUri, null, null)
                            if (rows > 0 || !f.exists()) {
                                deletedOriginals.add(raw)
                            }
                        } catch (_: Exception) {
                            if (!f.exists()) deletedOriginals.add(raw)
                        }
                    }
                }
            }

            runOnUiThread {
                if (needConsentPairs.isEmpty() || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
                    if (singleBoolResult != null) {
                        singleBoolResult.success(deletedOriginals.isNotEmpty())
                    } else {
                        listResult?.success(deletedOriginals)
                    }
                    return@runOnUiThread
                }
                try {
                    val pendingIntent = MediaStore.createDeleteRequest(
                        contentResolver,
                        needConsentPairs.map { it.second },
                    )
                    pendingDeleteMediaResult?.success(ArrayList(pendingDeleteMediaAlreadyDeleted))
                    pendingDeleteMediaAlreadyDeleted.clear()
                    pendingDeleteMediaAlreadyDeleted.addAll(deletedOriginals)
                    pendingDeleteMediaPromptedOriginals.clear()
                    pendingDeleteMediaPromptedOriginals.addAll(needConsentPairs.map { it.first })
                    pendingDeleteMediaResult = if (singleBoolResult != null) {
                        object : MethodChannel.Result {
                            override fun success(res: Any?) {
                                val list = res as? List<*>
                                singleBoolResult.success(!list.isNullOrEmpty())
                            }
                            override fun error(code: String, msg: String?, details: Any?) {
                                singleBoolResult.success(false)
                            }
                            override fun notImplemented() {
                                singleBoolResult.success(false)
                            }
                        }
                    } else {
                        listResult
                    }
                    @Suppress("DEPRECATION")
                    startIntentSenderForResult(
                        pendingIntent.intentSender,
                        REQ_DELETE_MEDIA,
                        null,
                        0,
                        0,
                        0,
                    )
                } catch (_: Exception) {
                    if (singleBoolResult != null) {
                        singleBoolResult.success(deletedOriginals.isNotEmpty())
                    } else {
                        listResult?.success(deletedOriginals)
                    }
                }
            }
        }.start()
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode == REQ_WRITE_SETTINGS) {
            val cb = pendingWriteSettingsResult
            pendingWriteSettingsResult = null
            val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.M || Settings.System.canWrite(this)
            cb?.success(granted)
            return
        }
        if (requestCode == REQ_DELETE_MEDIA) {
            val cb = pendingDeleteMediaResult
            pendingDeleteMediaResult = null
            val finalDeleted = ArrayList<String>(pendingDeleteMediaAlreadyDeleted)
            if (resultCode == Activity.RESULT_OK) {
                finalDeleted.addAll(pendingDeleteMediaPromptedOriginals)
            }
            pendingDeleteMediaAlreadyDeleted.clear()
            pendingDeleteMediaPromptedOriginals.clear()
            cb?.success(finalDeleted)
            return
        }
        if (requestCode == REQ_PICK_PHOTOS) {
            val cb = pendingPickPhotosResult
            pendingPickPhotosResult = null
            if (cb != null) {
                if (resultCode != Activity.RESULT_OK || data == null) {
                    cb.success(emptyList<String>())
                    return
                }
                val collected = LinkedHashSet<Uri>()
                data.data?.let { collected.add(it) }
                data.clipData?.let { clip ->
                    for (i in 0 until clip.itemCount) {
                        clip.getItemAt(i)?.uri?.let { collected.add(it) }
                    }
                }
                val out = collected.map { uri ->
                    try {
                        contentResolver.takePersistableUriPermission(
                            uri,
                            Intent.FLAG_GRANT_READ_URI_PERMISSION
                        )
                    } catch (_: SecurityException) {
                        // Picker URI may remain valid for session / be materialized to cache.
                    }
                    uri.toString()
                }
                cb.success(out)
            }
            return
        }
        super.onActivityResult(requestCode, resultCode, data)
    }

    private fun checkUriReadable(uriStr: String): Boolean {
        return try {
            val uri = Uri.parse(uriStr)
            contentResolver.openAssetFileDescriptor(uri, "r")?.use { true } ?: false
        } catch (_: Exception) {
            false
        }
    }

    private fun isOpenCameraIntent(intent: Intent?): Boolean {
        return intent?.action == ACTION_OPEN_CAMERA
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (isOpenCameraIntent(intent)) {
            val channel = shareChannel
            if (channel != null) {
                channel.invokeMethod("onOpenCameraShortcut", null)
            } else {
                pendingOpenCamera = true
            }
            return
        }
        val uris = extractSharedUris(intent) ?: return
        if (uris.isEmpty()) return
        val channel = shareChannel
        if (channel != null) {
            channel.invokeMethod("onSharedUris", uris)
        } else {
            pendingSharedUris.addAll(uris)
        }
    }

    private fun extractSharedUris(intent: Intent?): List<String>? {
        if (intent == null) return null
        val collected = LinkedHashSet<Uri>()
        when (intent.action) {
            Intent.ACTION_SEND -> {
                getParcelableUriExtra(intent, Intent.EXTRA_STREAM)?.let { collected.add(it) }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                getParcelableUriArrayListExtra(intent, Intent.EXTRA_STREAM)?.let { collected.addAll(it) }
            }
            else -> return null
        }

        intent.clipData?.let { clip ->
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i)?.uri?.let { collected.add(it) }
            }
        }
        if (collected.isEmpty()) return emptyList()

        val takeFlags = intent.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION
        return collected.map { uri ->
            if (takeFlags != 0) {
                try {
                    contentResolver.takePersistableUriPermission(
                        uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION
                    )
                } catch (_: SecurityException) {
                    // Temporary share grant from third-party app; valid during active session.
                }
            }
            uri.toString()
        }
    }

    @Suppress("DEPRECATION")
    private fun getParcelableUriExtra(intent: Intent, key: String): Uri? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(key, Uri::class.java)
        } else {
            intent.getParcelableExtra(key)
        }
    }

    @Suppress("DEPRECATION")
    private fun getParcelableUriArrayListExtra(intent: Intent, key: String): ArrayList<Uri>? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableArrayListExtra(key, Uri::class.java)
        } else {
            intent.getParcelableArrayListExtra(key)
        }
    }

    private fun scanPmCameraMediaStoreUris(): List<String> {
        val hasPerm = hasMediaReadPermission()
        val supportedExts = setOf(
            "jpg", "jpeg", "jpe", "jif", "jfif", "png", "tif", "tiff", "bmp", "webp", "gif",
            "heic", "heif", "hif", "avif", "arw", "dng", "pmdng", "cr2", "cr3", "crw", "nef",
            "nrw", "raf", "orf", "ori", "rw2", "pef", "srw", "3fr", "fff",
            "iiq", "rwl", "erf", "mrw", "x3f", "mos", "kdc", "dcr", "sr2", "srf", "gpr"
        )
        fun isSupportedMedia(name: String, mime: String?): Boolean {
            val ext = name.substringAfterLast('.', "").lowercase()
            if (ext in supportedExts) return true
            val m = mime?.lowercase() ?: ""
            return m.startsWith("image/") || m.contains("dng") || m.contains("raw")
        }

        val out = ArrayList<String>()
        val seenIds = HashSet<Long>()
        val seenNames = HashSet<String>()
        // On Android Q+ (Scoped Storage), querying MediaStore without READ_MEDIA_IMAGES
        // still returns media owned by this app; with READ_MEDIA_IMAGES it returns ALL PMCamera media.
        if (hasPerm || Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val imgSelection = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                "(${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ? OR ${MediaStore.Images.Media.BUCKET_DISPLAY_NAME} = ?) AND ${MediaStore.MediaColumns.IS_PENDING} = 0"
            } else {
                "${MediaStore.MediaColumns.DATA} LIKE ?"
            }
            val imgSelectionArgs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                arrayOf("%PMCamera%", "PMCamera")
            } else {
                arrayOf("%PMCamera%")
            }
            val filesSelection = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ? AND ${MediaStore.MediaColumns.IS_PENDING} = 0"
            } else {
                "${MediaStore.MediaColumns.DATA} LIKE ?"
            }
            val filesSelectionArgs = arrayOf("%PMCamera%")
            val sortOrder = "${MediaStore.MediaColumns.DATE_ADDED} DESC"

            // 1. Query Images collection (works reliably for app-owned DNG/JPEG even without READ_MEDIA_IMAGES)
            try {
                val imgCollection = MediaStore.Images.Media.EXTERNAL_CONTENT_URI
                val imgProjection = arrayOf(
                    MediaStore.Images.Media._ID,
                    MediaStore.Images.Media.DISPLAY_NAME,
                    MediaStore.Images.Media.MIME_TYPE,
                )
                contentResolver.query(
                    imgCollection,
                    imgProjection,
                    imgSelection,
                    imgSelectionArgs,
                    sortOrder
                )?.use { cursor ->
                    val idCol = cursor.getColumnIndex(MediaStore.Images.Media._ID)
                    val nameCol = cursor.getColumnIndex(MediaStore.Images.Media.DISPLAY_NAME)
                    val mimeCol = cursor.getColumnIndex(MediaStore.Images.Media.MIME_TYPE)
                    while (cursor.moveToNext()) {
                        if (idCol < 0) continue
                        val id = cursor.getLong(idCol)
                        val name = if (nameCol >= 0) cursor.getString(nameCol) ?: "" else ""
                        val mime = if (mimeCol >= 0) cursor.getString(mimeCol) else null
                        if (!isSupportedMedia(name, mime)) continue
                        if (!seenIds.add(id)) continue
                        if (name.isNotBlank()) seenNames.add(name.trim().lowercase())
                        val uri = ContentUris.withAppendedId(imgCollection, id)
                        out.add(uri.toString())
                    }
                }
            } catch (_: Exception) {}

            // 2. Query Files collection for any non-image-indexed RAW formats in PMCamera
            try {
                val collection = MediaStore.Files.getContentUri("external")
                val projection = mutableListOf(
                    MediaStore.Files.FileColumns._ID,
                    MediaStore.Files.FileColumns.DISPLAY_NAME,
                    MediaStore.Files.FileColumns.MIME_TYPE,
                    MediaStore.Files.FileColumns.MEDIA_TYPE,
                )
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    projection.add(MediaStore.MediaColumns.RELATIVE_PATH)
                } else {
                    projection.add(MediaStore.MediaColumns.DATA)
                }
                contentResolver.query(
                    collection,
                    projection.toTypedArray(),
                    filesSelection,
                    filesSelectionArgs,
                    sortOrder
                )?.use { cursor ->
                    val idCol = cursor.getColumnIndex(MediaStore.Files.FileColumns._ID)
                    val nameCol = cursor.getColumnIndex(MediaStore.Files.FileColumns.DISPLAY_NAME)
                    val mimeCol = cursor.getColumnIndex(MediaStore.Files.FileColumns.MIME_TYPE)
                    val typeCol = cursor.getColumnIndex(MediaStore.Files.FileColumns.MEDIA_TYPE)
                    while (cursor.moveToNext()) {
                        if (idCol < 0) continue
                        val id = cursor.getLong(idCol)
                        val name = if (nameCol >= 0) cursor.getString(nameCol) ?: "" else ""
                        val mime = if (mimeCol >= 0) cursor.getString(mimeCol) else null
                        if (!isSupportedMedia(name, mime)) continue
                        if (!seenIds.add(id)) continue
                        if (name.isNotBlank()) seenNames.add(name.trim().lowercase())
                        val mediaType = if (typeCol >= 0) cursor.getInt(typeCol) else MediaStore.Files.FileColumns.MEDIA_TYPE_NONE
                        val uri = if (mediaType == MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE) {
                            ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, id)
                        } else {
                            ContentUris.withAppendedId(collection, id)
                        }
                        out.add(uri.toString())
                    }
                }
            } catch (_: Exception) {}

            // 3. Direct filesystem fallback when media permission is granted (catches unindexed files)
            if (hasPerm) {
                try {
                    @Suppress("DEPRECATION")
                    val pmDirs = listOf(
                        File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS), "Photon Meteor/PMCamera"),
                        File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES), "Photon Meteor/PMCamera"),
                    )
                    val unindexedMediaPaths = ArrayList<String>()
                    for (pmDir in pmDirs) {
                        if (!pmDir.isDirectory) continue
                        val files = pmDir.listFiles()?.sortedByDescending { it.lastModified() } ?: emptyList()
                        for (f in files) {
                            if (!f.isFile || f.length() <= 0L) continue
                            val name = f.name
                            if (name.startsWith(".")) continue
                            val ext = name.substringAfterLast('.', "").lowercase()
                            if (ext !in supportedExts) continue
                            if (seenNames.add(name.trim().lowercase())) {
                                if (ext != "pmdng") {
                                    unindexedMediaPaths.add(f.absolutePath)
                                }
                                out.add(f.absolutePath)
                            }
                        }
                    }
                    if (unindexedMediaPaths.isNotEmpty()) {
                        MediaScannerConnection.scanFile(
                            applicationContext,
                            unindexedMediaPaths.toTypedArray(),
                            null,
                            null,
                        )
                    }
                } catch (_: Exception) {}
            }
        }
        return out
    }

    private fun decodeHeicFileToPng(srcPath: String, destPath: String) {
        val srcFile = File(srcPath)
        if (!srcFile.exists()) {
            throw IllegalArgumentException("Source HEIC file does not exist: $srcPath")
        }
        val bitmap: Bitmap = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            val source = ImageDecoder.createSource(srcFile)
            ImageDecoder.decodeBitmap(source) { decoder, _, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                decoder.isMutableRequired = false
            }
        } else {
            BitmapFactory.decodeFile(srcPath)
                ?: throw IllegalStateException("BitmapFactory failed to decode HEIC: $srcPath")
        }
        try {
            val destFile = File(destPath)
            destFile.parentFile?.mkdirs()
            val tmpFile = File("$destPath.tmp")
            FileOutputStream(tmpFile).use { fos ->
                if (!bitmap.compress(Bitmap.CompressFormat.PNG, 100, fos)) {
                    throw IllegalStateException("PNG compression failed for $destPath")
                }
                fos.flush()
            }
            if (destFile.exists()) {
                destFile.delete()
            }
            if (!tmpFile.renameTo(destFile)) {
                tmpFile.copyTo(destFile, overwrite = true)
                tmpFile.delete()
            }
        } finally {
            bitmap.recycle()
        }
    }

    private fun savePmdngToDocumentsPmCamera(srcFile: File, fileName: String): String {
        if (!srcFile.exists()) {
            throw IllegalStateException("Source pmdng does not exist: ${srcFile.absolutePath}")
        }
        val resolver = contentResolver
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
            return dst.absolutePath
        }
    }

    private fun savePmreToDocuments(fileName: String, content: String): String {
        val safeName = if (fileName.endsWith(".pmre", ignoreCase = true)) fileName else "$fileName.pmre"
        val bytes = content.toByteArray(Charsets.UTF_8)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = contentResolver
            val collection = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val relPath = "${Environment.DIRECTORY_DOCUMENTS}/Photon Meteor/PMRE/"
            // Replace existing entry with same display name in PMRE folder
            val sel = "${MediaStore.MediaColumns.DISPLAY_NAME} = ? AND ${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?"
            val selArgs = arrayOf(safeName, "%Photon Meteor/PMRE%")
            var existingUri: Uri? = null
            resolver.query(collection, arrayOf(MediaStore.MediaColumns._ID), sel, selArgs, null)?.use { c ->
                if (c.moveToFirst()) {
                    val id = c.getLong(0)
                    existingUri = android.content.ContentUris.withAppendedId(collection, id)
                }
            }
            val targetUri = existingUri ?: run {
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, safeName)
                    put(MediaStore.MediaColumns.MIME_TYPE, "application/octet-stream")
                    put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                resolver.insert(collection, values)
                    ?: throw IllegalStateException("Failed to create MediaStore entry for $safeName")
            }
            resolver.openOutputStream(targetUri, "wt")?.use { out ->
                out.write(bytes)
                out.flush()
            } ?: throw IllegalStateException("Cannot open output stream for $targetUri")
            if (existingUri == null) {
                val done = ContentValues().apply {
                    put(MediaStore.MediaColumns.IS_PENDING, 0)
                }
                resolver.update(targetUri, done, null, null)
            }
            return targetUri.toString()
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS),
                "Photon Meteor/PMRE",
            )
            if (!dir.exists()) dir.mkdirs()
            val dst = File(dir, safeName)
            dst.writeBytes(bytes)
            return dst.absolutePath
        }
    }

    private fun scanPmreFromDocuments(): List<Map<String, Any>> {
        val results = mutableListOf<Map<String, Any>>()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = contentResolver
            val collection = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            val projection = arrayOf(
                MediaStore.MediaColumns._ID,
                MediaStore.MediaColumns.DISPLAY_NAME,
                MediaStore.MediaColumns.DATE_MODIFIED,
            )
            val sel = "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ? AND ${MediaStore.MediaColumns.DISPLAY_NAME} LIKE ?"
            val selArgs = arrayOf("%Photon Meteor/PMRE%", "%.pmre")
            resolver.query(collection, projection, sel, selArgs, "${MediaStore.MediaColumns.DATE_MODIFIED} DESC")?.use { c ->
                val idIdx = c.getColumnIndexOrThrow(MediaStore.MediaColumns._ID)
                val nameIdx = c.getColumnIndexOrThrow(MediaStore.MediaColumns.DISPLAY_NAME)
                val modIdx = c.getColumnIndexOrThrow(MediaStore.MediaColumns.DATE_MODIFIED)
                while (c.moveToNext()) {
                    val id = c.getLong(idIdx)
                    val name = c.getString(nameIdx) ?: continue
                    val modSec = c.getLong(modIdx)
                    val uri = android.content.ContentUris.withAppendedId(collection, id)
                    val content = try {
                        resolver.openInputStream(uri)?.bufferedReader(Charsets.UTF_8)?.use { it.readText() }
                    } catch (_: Exception) {
                        null
                    }
                    if (!content.isNullOrBlank()) {
                        results.add(
                            mapOf(
                                "fileName" to name,
                                "uri" to uri.toString(),
                                "modifiedMs" to (modSec * 1000L),
                                "content" to content,
                            )
                        )
                    }
                }
            }
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS),
                "Photon Meteor/PMRE",
            )
            if (dir.exists() && dir.isDirectory) {
                dir.listFiles()?.filter { it.isFile && it.name.endsWith(".pmre", ignoreCase = true) }?.forEach { f ->
                    val content = try { f.readText(Charsets.UTF_8) } catch (_: Exception) { null }
                    if (!content.isNullOrBlank()) {
                        results.add(
                            mapOf(
                                "fileName" to f.name,
                                "uri" to f.absolutePath,
                                "modifiedMs" to f.lastModified(),
                                "content" to content,
                            )
                        )
                    }
                }
            }
        }
        return results
    }

    private fun deletePmreFromDocuments(fileName: String): Boolean {
        val safeName = if (fileName.endsWith(".pmre", ignoreCase = true)) fileName else "$fileName.pmre"
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val resolver = contentResolver
                val collection = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                val sel = "${MediaStore.MediaColumns.DISPLAY_NAME} = ? AND ${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?"
                val selArgs = arrayOf(safeName, "%Photon Meteor/PMRE%")
                resolver.delete(collection, sel, selArgs) > 0
            } else {
                @Suppress("DEPRECATION")
                val f = File(
                    Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS),
                    "Photon Meteor/PMRE/$safeName",
                )
                !f.exists() || f.delete()
            }
        } catch (_: Exception) {
            false
        }
    }
}
