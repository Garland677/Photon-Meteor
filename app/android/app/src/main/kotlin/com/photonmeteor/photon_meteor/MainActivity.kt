package com.photonmeteor.photon_meteor

import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.graphics.Color
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.ext.SdkExtensions
import android.provider.MediaStore
import android.provider.OpenableColumns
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
        private const val REQ_PICK_PHOTOS = 9101
        private const val ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES"
        private const val EXTRA_PICK_IMAGES_MAX = "android.provider.extra.PICK_IMAGES_MAX"
    }

    private var shareChannel: MethodChannel? = null
    private val pendingSharedUris = mutableListOf<String>()
    private var pendingPickPhotosResult: MethodChannel.Result? = null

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
                    if (tempPath.isNullOrEmpty() || fileName.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing tempPath or fileName", null)
                        return@setMethodCallHandler
                    }
                    try {
                        val saved = saveToPicturesPhotonMeteor(tempPath, fileName, mimeType)
                        result.success(saved)
                    } catch (e: Exception) {
                        result.error("SAVE_ERROR", e.message, null)
                    }
                }
                "materializeContentUri" -> {
                    val uriStr = call.argument<String>("uri")
                    val destPath = call.argument<String>("destPath")
                    if (uriStr.isNullOrEmpty() || destPath.isNullOrEmpty()) {
                        result.error("ARG_ERROR", "Missing uri or destPath", null)
                        return@setMethodCallHandler
                    }
                    try {
                        materializeUri(uriStr, destPath)
                        result.success(destPath)
                    } catch (e: Exception) {
                        result.error("ORIGINAL_MISSING", e.message, null)
                    }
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
                "pickPhotos" -> {
                    launchAndroidPhotoPicker(result)
                }
                "savePresetToDownloads" -> {
                    val fileName = call.argument<String>("fileName")
                    val content = call.argument<String>("content")
                    if (fileName.isNullOrEmpty() || content == null) {
                        result.error("ARG_ERROR", "Missing fileName or content", null)
                        return@setMethodCallHandler
                    }
                    try {
                        val saved = savePresetToDownloads(fileName, content)
                        result.success(saved)
                    } catch (e: Exception) {
                        result.error("SAVE_ERROR", e.message, null)
                    }
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun savePresetToDownloads(fileName: String, content: String): String {
        val bytes = content.toByteArray(Charsets.UTF_8)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = contentResolver
            val collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI
            val relativePath = "${Environment.DIRECTORY_DOWNLOADS}/Photon Meteor/Lightplates"
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, fileName)
                put(MediaStore.Downloads.MIME_TYPE, "application/octet-stream")
                put(MediaStore.Downloads.RELATIVE_PATH, relativePath)
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val itemUri = resolver.insert(collection, values)
                ?: throw IllegalStateException("Failed to create Downloads MediaStore entry")
            try {
                resolver.openOutputStream(itemUri)?.use { out ->
                    out.write(bytes)
                    out.flush()
                } ?: throw IllegalStateException("Failed to open Downloads output stream")

                val done = ContentValues().apply {
                    put(MediaStore.Downloads.IS_PENDING, 0)
                }
                resolver.update(itemUri, done, null, null)
                return "Download/Photon Meteor/Lightplates/$fileName"
            } catch (e: Exception) {
                resolver.delete(itemUri, null, null)
                throw e
            }
        } else {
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
            return dst.absolutePath
        }
    }

    private fun saveToPicturesPhotonMeteor(
        tempPath: String,
        fileName: String,
        mimeType: String
    ): String {
        val srcFile = File(tempPath)
        if (!srcFile.exists()) {
            throw IllegalStateException("Temporary export file missing: $tempPath")
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.Images.Media.DISPLAY_NAME, fileName)
                put(MediaStore.Images.Media.MIME_TYPE, mimeType)
                put(
                    MediaStore.Images.Media.RELATIVE_PATH,
                    "${Environment.DIRECTORY_PICTURES}/Photon Meteor"
                )
                put(MediaStore.Images.Media.IS_PENDING, 1)
            }
            val resolver = contentResolver
            val collection = MediaStore.Images.Media.EXTERNAL_CONTENT_URI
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
                srcFile.delete()
                return itemUri.toString()
            } catch (e: Exception) {
                resolver.delete(itemUri, null, null)
                throw e
            }
        } else {
            @Suppress("DEPRECATION")
            val dir = File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES),
                "Photon Meteor"
            )
            if (!dir.exists()) dir.mkdirs()
            val dst = File(dir, fileName)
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

    private fun materializeUri(uriStr: String, destPath: String) {
        val uri = Uri.parse(uriStr)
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

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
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

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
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
}
