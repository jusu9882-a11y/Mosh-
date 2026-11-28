package com.jusu.mosh

import androidx.activity.ComponentActivity
import androidx.camera.view.PreviewView
import androidx.lifecycle.LifecycleOwner
import java.io.Closeable
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * CameraX-to-host frame bridge with an explicit bounded hand-off queue.
 *
 * CameraX owns and closes each ImageProxy inside CameraXDevice. This class only
 * queues the copied CameraFrame value, never a framework image or native buffer.
 * When consumers fall behind, the oldest queued frame is discarded so callers
 * receive recent frames instead of building unbounded latency.
 *
 * Construct on the Activity main thread before STARTED, then call start().
 */
class MoshCameraSession(
    activity: ComponentActivity,
    lifecycleOwner: LifecycleOwner,
    previewView: PreviewView,
    queueCapacity: Int = DEFAULT_QUEUE_CAPACITY,
    private val onError: (Throwable) -> Unit = {}
) : Closeable {
    companion object {
        const val DEFAULT_QUEUE_CAPACITY = 3
    }

    private val frames: ArrayBlockingQueue<CameraXDevice.CameraFrame>
    private val closed = AtomicBoolean(false)
    private val droppedFrames = AtomicLong(0)
    private val camera: CameraXDevice

    init {
        require(queueCapacity > 0) { "Camera frame queue capacity must be positive" }
        frames = ArrayBlockingQueue(queueCapacity)
        camera = CameraXDevice(
            activity = activity,
            lifecycleOwner = lifecycleOwner,
            previewView = previewView,
            onFrame = ::offerFrame,
            onError = { error -> if (!closed.get()) onError(error) }
        )
    }

    fun isSupported(): Boolean = camera.isSupported()

    fun hasPermission(): Boolean = camera.hasPermission()

    /** Requests permission if needed, then starts preview and latest-frame analysis. */
    fun start(lens: CameraXDevice.Lens = CameraXDevice.Lens.BACK) {
        check(!closed.get()) { "Camera session is closed" }
        camera.open(lens)
    }

    /**
     * Returns the next copied frame, or null when no frame arrives before timeout.
     * This method may block; do not call it from Android's main thread.
     */
    @Throws(InterruptedException::class)
    fun pollFrame(timeout: Long, unit: TimeUnit): CameraXDevice.CameraFrame? {
        require(timeout >= 0) { "Timeout cannot be negative" }
        check(!closed.get()) { "Camera session is closed" }
        return frames.poll(timeout, unit)
    }

    /** Number of frames discarded because the consumer could not keep up. */
    fun droppedFrameCount(): Long = droppedFrames.get()

    /** Number of copied frames currently waiting for the host consumer. */
    fun queuedFrameCount(): Int = frames.size

    private fun offerFrame(frame: CameraXDevice.CameraFrame) {
        if (closed.get()) return
        if (frames.offer(frame)) return

        // The analyzer is single-threaded, so this drop-oldest retry preserves
        // ordering while keeping the queue bounded under consumer backpressure.
        frames.poll()
        droppedFrames.incrementAndGet()
        if (!closed.get()) frames.offer(frame)
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        camera.close()
        frames.clear()
    }
}
