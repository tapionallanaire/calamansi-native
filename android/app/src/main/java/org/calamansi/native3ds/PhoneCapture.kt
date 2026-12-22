package org.calamansi.native3ds

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.View
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import kotlin.math.abs

/**
 * The phone's microphone and camera for games that use the console's. Neither is asked for before a game
 * starts to listen or look, and neither stays open after it stops.
 */
class PhoneCapture(private val act: ComponentActivity) {

    companion object {
        private const val TAG = "CalamansiNative"
        private const val MICROPHONE = 1
        private const val CAMERA = 2
        private const val WIDTH = 640
        private const val HEIGHT = 480
        const val BACK = 0
        const val FRONT = 1
        const val NONE = 2

        private fun prefs(ctx: Context) = ctx.getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE)
        private fun microphone(ctx: Context) = prefs(ctx).getBoolean("microphone", true)
        private fun camera(ctx: Context) = prefs(ctx).getInt("camera", BACK).coerceIn(BACK, NONE)

        /** The side panel's rows. */
        fun rows(ctx: Context, rebuild: () -> Unit): List<View> = listOf(
            CalamansiTheme.settingRow(
                ctx,
                "Microphone",
                "Games hear this device's microphone. Android asks the first time one listens",
                if (microphone(ctx)) "AUTO" else "OFF",
            ) {
                prefs(ctx).edit().putBoolean("microphone", !microphone(ctx)).apply()
                rebuild()
            },
            CalamansiTheme.settingRow(
                ctx,
                "Camera",
                "What games see through the console's cameras. Android asks the first time one looks",
                arrayOf("BACK", "FRONT", "OFF")[camera(ctx)],
            ) {
                prefs(ctx).edit().putInt("camera", (camera(ctx) + 1) % 3).apply()
                rebuild()
            },
        )

        /** Degrees clockwise a camera's picture has to be turned to be upright on a screen turned by [screen]. */
        fun turn(sensor: Int, screen: Int, front: Boolean): Int =
            (if (front) sensor + screen else sensor - screen + 360) % 360
    }

    /** What this session already asked for, so a no is a no until the next one. */
    private var asked = 0
    private var launcher: ActivityResultLauncher<Array<String>>? = null

    private var thread: HandlerThread? = null
    private var device: CameraDevice? = null
    private var reader: ImageReader? = null
    private var facing = NONE

    private fun granted(permission: String) = act.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    /** Follows what the game uses. Called each second while it runs in front. */
    fun poll() {
        val wanted = NativeBridge.nativeCapturesWanted()
        val chosen = (if (microphone(act)) MICROPHONE else 0) or (if (camera(act) != NONE) CAMERA else 0)
        val permitted = (if (granted(Manifest.permission.RECORD_AUDIO)) MICROPHONE else 0) or
            (if (granted(Manifest.permission.CAMERA)) CAMERA else 0)
        NativeBridge.nativeAllowCaptures(chosen and permitted)

        val ask = wanted and chosen and permitted.inv() and asked.inv()
        if (ask != 0 && launcher == null) {
            asked = asked or ask
            launcher = act.activityResultRegistry.register("captures", ActivityResultContracts.RequestMultiplePermissions()) {
                launcher?.unregister()
                launcher = null
            }.also {
                it.launch(
                    listOfNotNull(
                        Manifest.permission.RECORD_AUDIO.takeIf { ask and MICROPHONE != 0 },
                        Manifest.permission.CAMERA.takeIf { ask and CAMERA != 0 },
                    ).toTypedArray(),
                )
            }
        }

        val look = if (wanted and chosen and permitted and CAMERA != 0) camera(act) else NONE
        if (look != facing) {
            closeCamera()
            if (look != NONE) openCamera(look)
        }
    }

    /** Lets go of both, while the game is not in front. */
    fun stop() {
        NativeBridge.nativeAllowCaptures(0)
        closeCamera()
    }

    @SuppressLint("MissingPermission") // poll only opens it once it is granted
    private fun openCamera(look: Int) {
        // kept even when it fails, so it is tried once and not each second
        facing = look
        val manager = act.getSystemService(Context.CAMERA_SERVICE) as? CameraManager ?: return
        try {
            val lens = if (look == FRONT) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
            val ids = manager.cameraIdList
            val id = ids.firstOrNull { manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == lens }
                ?: ids.firstOrNull()
            if (id == null) {
                Log.w(TAG, "No camera on this device")
                return
            }
            val about = manager.getCameraCharacteristics(id)
            val size = about.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                ?.getOutputSizes(ImageFormat.YUV_420_888)
                ?.minByOrNull { abs(it.width - WIDTH) + abs(it.height - HEIGHT) } ?: return
            val sensor = about.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
            val front = about.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT
            val on = HandlerThread("camera").apply { start() }
            thread = on
            val handler = Handler(on.looper)
            val pictures = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
            reader = pictures
            pictures.setOnImageAvailableListener({ from ->
                from.acquireLatestImage()?.use { image ->
                    val (y, u, v) = image.planes
                    @Suppress("DEPRECATION")
                    val screen = (act.windowManager.defaultDisplay.rotation) * 90
                    NativeBridge.nativeCameraPicture(
                        y.buffer, u.buffer, v.buffer, y.rowStride, u.rowStride, u.pixelStride,
                        image.width, image.height, turn(sensor, screen, front),
                    )
                }
            }, handler)
            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(camera: CameraDevice) {
                    // closed again before it opened
                    if (reader !== pictures) return camera.close()
                    device = camera
                    start(camera, pictures, handler)
                }

                override fun onDisconnected(camera: CameraDevice) = camera.close()

                override fun onError(camera: CameraDevice, error: Int) {
                    Log.w(TAG, "The camera stopped, error $error")
                    camera.close()
                }
            }, Handler(act.mainLooper))
        } catch (e: CameraAccessException) {
            Log.w(TAG, "The camera can't be opened: ${e.message}")
            releaseReader()
        } catch (e: SecurityException) {
            Log.w(TAG, "The camera is not allowed: ${e.message}")
            releaseReader()
        }
    }

    private fun start(camera: CameraDevice, pictures: ImageReader, handler: Handler) {
        try {
            @Suppress("DEPRECATION")
            camera.createCaptureSession(listOf(pictures.surface), object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(session: CameraCaptureSession) {
                    try {
                        val request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply { addTarget(pictures.surface) }
                        session.setRepeatingRequest(request.build(), null, handler)
                    } catch (e: CameraAccessException) {
                        Log.w(TAG, "The camera gives no pictures: ${e.message}")
                    } catch (_: IllegalStateException) {
                        // closed meanwhile
                    }
                }

                override fun onConfigureFailed(session: CameraCaptureSession) {
                    Log.w(TAG, "The camera gives no pictures")
                }
            }, handler)
        } catch (e: CameraAccessException) {
            Log.w(TAG, "The camera gives no pictures: ${e.message}")
        } catch (_: IllegalStateException) {
            // closed meanwhile
        }
    }

    private fun closeCamera() {
        facing = NONE
        device?.close()
        device = null
        releaseReader()
    }

    private fun releaseReader() {
        val (pictures, on) = reader to thread
        reader = null
        thread = null
        // on its own thread, after a picture being read
        on?.let { Handler(it.looper).post { pictures?.close() } }
        on?.quitSafely()
    }
}
