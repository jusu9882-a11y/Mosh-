package com.jusu.mosh

import android.content.Context
import androidx.activity.ComponentActivity
import androidx.camera.view.PreviewView
import androidx.lifecycle.LifecycleOwner
import java.util.concurrent.TimeUnit

/**
 * Kotlin owner for one native Mosh interpreter instance and its optional
 * Activity-scoped camera resource.
 *
 * Calls into the Rust interpreter are serialized. Camera frame polling is a
 * separate blocking host operation and must run on a worker thread.
 */
class MoshRuntime(context: Context) : AutoCloseable {
    private val deviceHost = AndroidDeviceHost(context.applicationContext)
    private var handle: Long = nativeCreate(deviceHost)

    @Volatile
    private var cameraSession: MoshCameraSession? = null

    init {
        check(handle != 0L) { "Unable to create the native Mosh runtime" }
    }

    @Synchronized
    fun eval(source: String): String {
        check(handle != 0L) { "Mosh runtime is closed" }
        return nativeEval(handle, source)
    }

    fun version(): String = nativeVersion()

    /**
     * Attach an Activity-owned preview and CameraX session to this runtime.
     * Call on the Android main thread before the Activity reaches STARTED.
     * The session is created but does not request permission or start capture
     * until [startCamera] is called.
     */
    @Synchronized
    fun attachCamera(
        activity: ComponentActivity,
        lifecycleOwner: LifecycleOwner,
        previewView: PreviewView,
        queueCapacity: Int = MoshCameraSession.DEFAULT_QUEUE_CAPACITY,
        onError: (Throwable) -> Unit = {}
    ) {
        check(handle != 0L) { "Mosh runtime is closed" }
        cameraSession?.close()
        cameraSession = MoshCameraSession(
            activity = activity,
            lifecycleOwner = lifecycleOwner,
            previewView = previewView,
            queueCapacity = queueCapacity,
            onError = onError
        )
    }

    /** Start preview and image analysis; permission is requested when needed. */
    @Synchronized
    fun startCamera(lens: CameraXDevice.Lens = CameraXDevice.Lens.BACK) {
        check(handle != 0L) { "Mosh runtime is closed" }
        val session = checkNotNull(cameraSession) {
            "Call attachCamera() before startCamera()"
        }
        session.start(lens)
    }

    /**
     * Get the next copied luminance frame, or null on timeout.
     * Must be called from a worker thread, never the Android main thread.
     */
    fun pollCameraFrame(timeout: Long, unit: TimeUnit): CameraXDevice.CameraFrame? {
        val session = checkNotNull(cameraSession) { "Camera is not attached" }
        val frame = session.pollFrame(timeout, unit)
        if (frame != null) {
            // Serialize the short JNI copy with close(); polling remains outside the monitor.
            synchronized(this) {
                check(handle != 0L) { "Mosh runtime is closed" }
                check(nativeSubmitCameraFrame(handle, frame.width, frame.height, frame.rotationDegrees, frame.timestampNanos, frame.rowStride, frame.pixelStride, frame.luma)) {
                    "Native Mosh runtime rejected the camera frame layout"
                }
            }
        }
        return frame
    }

    fun cameraDroppedFrameCount(): Long =
        cameraSession?.droppedFrameCount() ?: 0L

    fun cameraQueuedFrameCount(): Int =
        cameraSession?.queuedFrameCount() ?: 0

    /** Stop capture and release the Activity-scoped camera resources. */
    @Synchronized
    fun detachCamera() {
        cameraSession?.close()
        cameraSession = null
    }

    @Synchronized
    override fun close() {
        detachCamera()
        if (handle != 0L) {
            nativeFree(handle)
            handle = 0L
        }
    }

    private external fun nativeCreate(host: AndroidDeviceHost): Long
    private external fun nativeFree(handle: Long)
    private external fun nativeEval(handle: Long, source: String): String
    private external fun nativeVersion(): String
    private external fun nativeSubmitCameraFrame(handle: Long, width: Int, height: Int, rotationDegrees: Int, timestampNanos: Long, rowStride: Int, pixelStride: Int, luma: ByteArray): Boolean

    companion object {
        init {
            System.loadLibrary("moshc")
        }
    }
}
