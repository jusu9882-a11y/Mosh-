package com.jusu.mosh

import android.content.Context
import android.hardware.SensorManager
import androidx.activity.ComponentActivity
import androidx.camera.view.PreviewView
import androidx.lifecycle.LifecycleOwner
import java.util.concurrent.TimeUnit

/**
 * Kotlin owner for one native Mosh interpreter instance and its optional
 * Activity-scoped camera and live sensor resources.
 *
 * Calls into the Rust interpreter are serialized. Camera and sensor polling
 * are blocking host operations and must run on worker threads.
 */
class MoshRuntime(context: Context) : AutoCloseable {
    private val appContext = context.applicationContext
    private val deviceHost = AndroidDeviceHost(appContext)
    private var handle: Long = nativeCreate(deviceHost)

    @Volatile
    private var cameraSession: MoshCameraSession? = null

    @Volatile
    private var sensorStream: AndroidSensorStream? = null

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

    /**
     * Attach one real Android hardware sensor to this runtime.
     * Sensor events are copied into a bounded queue. The LifecycleOwner controls
     * automatic registration and unregistration; no sensor permission is added
     * for ordinary motion/environment sensors.
     */
    @Synchronized
    fun attachSensorStream(
        lifecycleOwner: LifecycleOwner,
        sensorType: Int,
        samplingPeriodUs: Int = SensorManager.SENSOR_DELAY_NORMAL,
        queueCapacity: Int = AndroidSensorStream.DEFAULT_QUEUE_CAPACITY,
        onError: (Throwable) -> Unit = {}
    ) {
        check(handle != 0L) { "Mosh runtime is closed" }
        sensorStream?.close()
        sensorStream = AndroidSensorStream(
            context = appContext,
            lifecycleOwner = lifecycleOwner,
            sensorType = sensorType,
            samplingPeriodUs = samplingPeriodUs,
            queueCapacity = queueCapacity,
            onError = onError
        )
    }

    /** Begin sensor delivery; it starts immediately only while the owner is STARTED. */
    @Synchronized
    fun startSensorStream() {
        check(handle != 0L) { "Mosh runtime is closed" }
        checkNotNull(sensorStream) { "Call attachSensorStream() before startSensorStream()" }.start()
    }

    /**
     * Read the next copied sensor event, or null on timeout.
     * Must be called from a worker thread, never the Android main thread.
     */
    fun pollSensorEvent(timeout: Long, unit: TimeUnit): AndroidSensorStream.Reading? {
        val stream = checkNotNull(sensorStream) { "Sensor stream is not attached" }
        val reading = stream.poll(timeout, unit)
        if (reading != null) {
            // Serialize the native copy with eval()/close(); polling stays outside the monitor.
            synchronized(this) {
                check(handle != 0L) { "Mosh runtime is closed" }
                check(nativeSubmitSensorEvent(handle, reading.sensorType, reading.timestampNanos, reading.accuracy, reading.values)) {
                    "Native Mosh runtime rejected the sensor event"
                }
            }
        }
        return reading
    }

    fun sensorDroppedEventCount(): Long =
        sensorStream?.droppedEventCount() ?: 0L

    fun sensorQueuedEventCount(): Int =
        sensorStream?.queuedEventCount() ?: 0

    /** Stop sensor delivery while retaining the stream for a later start. */
    @Synchronized
    fun stopSensorStream() {
        sensorStream?.stop()
    }

    /** Release the sensor listener, callback thread, and queued readings. */
    @Synchronized
    fun detachSensorStream() {
        sensorStream?.close()
        sensorStream = null
    }

    @Synchronized
    override fun close() {
        detachCamera()
        detachSensorStream()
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
    private external fun nativeSubmitSensorEvent(handle: Long, sensorType: Int, timestampNanos: Long, accuracy: Int, values: FloatArray): Boolean

    companion object {
        init {
            System.loadLibrary("moshc")
        }
    }
}
