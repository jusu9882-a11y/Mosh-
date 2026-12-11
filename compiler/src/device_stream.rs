//! Bounded, owned device-event delivery primitives.
//!
//! Host adapters use these primitives to move data out of native callbacks without
//! retaining platform-owned objects. The queue is bounded and drops the oldest
//! pending item on overflow so live streams prefer freshness over stale backlog.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SENSOR_VALUES: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct SensorReading {
    pub sensor_type: i32,
    pub timestamp_ns: u64,
    pub accuracy: i32,
    pub values: Vec<f32>,
}

impl SensorReading {
    pub fn new(sensor_type: i32, timestamp_ns: u64, accuracy: i32, values: Vec<f32>) -> Result<Self, SensorEventError> {
        if sensor_type <= 0 { return Err(SensorEventError::InvalidSensorType); }
        if values.is_empty() || values.len() > MAX_SENSOR_VALUES { return Err(SensorEventError::InvalidValueCount); }
        if values.iter().any(|value| !value.is_finite()) { return Err(SensorEventError::NonFiniteValue); }
        Ok(Self { sensor_type, timestamp_ns, accuracy, values })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorEventError { InvalidSensorType, InvalidValueCount, NonFiniteValue }


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    EmptyDimensions,
    InvalidRotation,
    InvalidStride,
    BufferTooSmall,
    BufferTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LumaFrame {
    pub width: u32,
    pub height: u32,
    /// Clockwise rotation in degrees, as reported by the host camera adapter.
    pub rotation_degrees: u16,
    /// Monotonic capture timestamp in nanoseconds in the host clock domain.
    pub timestamp_ns: u64,
    pub row_stride: usize,
    pub pixel_stride: usize,
    /// Owned copy of the luminance plane. No native image/proxy is retained.
    pub luma: Vec<u8>,
}

impl LumaFrame {
    pub fn new(
        width: u32,
        height: u32,
        rotation_degrees: u16,
        timestamp_ns: u64,
        row_stride: usize,
        pixel_stride: usize,
        luma: Vec<u8>,
    ) -> Result<Self, FrameError> {
        if width == 0 || height == 0 {
            return Err(FrameError::EmptyDimensions);
        }
        if !matches!(rotation_degrees, 0 | 90 | 180 | 270) {
            return Err(FrameError::InvalidRotation);
        }
        if pixel_stride == 0 {
            return Err(FrameError::InvalidStride);
        }
        let last_column = (width as usize - 1)
            .checked_mul(pixel_stride)
            .ok_or(FrameError::InvalidStride)?;
        let minimum_row = last_column.checked_add(1).ok_or(FrameError::InvalidStride)?;
        if row_stride < minimum_row {
            return Err(FrameError::InvalidStride);
        }
        let last_row = (height as usize - 1)
            .checked_mul(row_stride)
            .ok_or(FrameError::InvalidStride)?;
        let required = last_row
            .checked_add(last_column)
            .and_then(|value| value.checked_add(1))
            .ok_or(FrameError::InvalidStride)?;
        if luma.len() < required {
            return Err(FrameError::BufferTooSmall);
        }
        if luma.len() > MAX_FRAME_BYTES {
            return Err(FrameError::BufferTooLarge);
        }
        Ok(Self {
            width,
            height,
            rotation_degrees,
            timestamp_ns,
            row_stride,
            pixel_stride,
            luma,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueConfigError {
    ZeroCapacity,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueRead<T> {
    Item(T),
    Timeout,
    Closed,
}

#[derive(Debug)]
struct QueueState<T> {
    items: VecDeque<T>,
    closed: bool,
    dropped: u64,
}

/// A multi-producer, multi-consumer queue with a strict item-count bound.
/// On overflow the oldest item is discarded, keeping real-time streams current.
#[derive(Debug)]
pub struct BoundedQueue<T> {
    capacity: usize,
    state: Mutex<QueueState<T>>,
    ready: Condvar,
}

impl<T> BoundedQueue<T> {
    pub fn new(capacity: usize) -> Result<Self, QueueConfigError> {
        if capacity == 0 {
            return Err(QueueConfigError::ZeroCapacity);
        }
        Ok(Self {
            capacity,
            state: Mutex::new(QueueState {
                items: VecDeque::with_capacity(capacity),
                closed: false,
                dropped: 0,
            }),
            ready: Condvar::new(),
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, QueueState<T>> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Enqueue an owned event. Returns false after the queue has been closed.
    pub fn push(&self, item: T) -> bool {
        let mut state = self.lock_state();
        if state.closed {
            return false;
        }
        if state.items.len() == self.capacity {
            state.items.pop_front();
            state.dropped = state.dropped.saturating_add(1);
        }
        state.items.push_back(item);
        self.ready.notify_one();
        true
    }

    /// Wait for one item. A closed queue drains already queued items before
    /// returning Closed. A zero timeout performs a non-blocking read.
    pub fn pop_timeout(&self, timeout: Duration) -> QueueRead<T> {
        let mut state = self.lock_state();
        if state.items.is_empty() && !state.closed && !timeout.is_zero() {
            let (next, wait) = self
                .ready
                .wait_timeout_while(state, timeout, |state| state.items.is_empty() && !state.closed)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            if state.items.is_empty() && !state.closed && wait.timed_out() {
                return QueueRead::Timeout;
            }
        }
        if let Some(item) = state.items.pop_front() {
            QueueRead::Item(item)
        } else if state.closed {
            QueueRead::Closed
        } else {
            QueueRead::Timeout
        }
    }

    /// Stop accepting events and wake all blocked readers.
    pub fn close(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        self.ready.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.lock_state().closed
    }

    pub fn len(&self) -> usize {
        self.lock_state().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dropped_count(&self) -> u64 {
        self.lock_state().dropped
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

/// Shareable queue handle intended for host callbacks and interpreter consumers.
pub type SharedBoundedQueue<T> = Arc<BoundedQueue<T>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_capacity() {
        assert!(matches!(BoundedQueue::<u8>::new(0), Err(QueueConfigError::ZeroCapacity)));
    }

    #[test]
    fn overflow_drops_oldest_and_preserves_latest_events() {
        let queue = BoundedQueue::new(2).unwrap();
        assert!(queue.push(1));
        assert!(queue.push(2));
        assert!(queue.push(3));
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.dropped_count(), 1);
        assert_eq!(queue.pop_timeout(Duration::ZERO), QueueRead::Item(2));
        assert_eq!(queue.pop_timeout(Duration::ZERO), QueueRead::Item(3));
    }

    #[test]
    fn close_rejects_new_events_and_drains_existing_events() {
        let queue = BoundedQueue::new(2).unwrap();
        assert!(queue.push("frame"));
        queue.close();
        assert!(queue.is_closed());
        assert!(!queue.push("late"));
        assert_eq!(queue.pop_timeout(Duration::ZERO), QueueRead::Item("frame"));
        assert_eq!(queue.pop_timeout(Duration::ZERO), QueueRead::Closed);
    }

    #[test]
    fn empty_open_queue_times_out() {
        let queue = BoundedQueue::<u8>::new(1).unwrap();
        assert_eq!(queue.pop_timeout(Duration::from_millis(1)), QueueRead::Timeout);
    }

    #[test]
    fn closing_queue_wakes_a_blocked_reader() {
        let queue = Arc::new(BoundedQueue::<u8>::new(1).unwrap());
        let reader_queue = queue.clone();
        let reader = std::thread::spawn(move || reader_queue.pop_timeout(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(10));
        queue.close();
        assert_eq!(reader.join().unwrap(), QueueRead::Closed);
    }

    #[test]
    fn frame_validates_layout_and_owns_the_plane() {
        let frame = LumaFrame::new(2, 2, 90, 123, 2, 1, vec![1, 2, 3, 4]).unwrap();
        assert_eq!(frame.width, 2);
        assert_eq!(frame.luma, vec![1, 2, 3, 4]);
        assert_eq!(
            LumaFrame::new(2, 2, 45, 123, 2, 1, vec![1, 2, 3, 4]).unwrap_err(),
            FrameError::InvalidRotation
        );
        assert_eq!(
            LumaFrame::new(2, 2, 0, 123, 2, 1, vec![1, 2, 3]).unwrap_err(),
            FrameError::BufferTooSmall
        );
    }

    #[test]
    fn frame_accepts_non_unit_pixel_stride_when_layout_is_valid() {
        let frame = LumaFrame::new(2, 2, 0, 7, 4, 2, vec![1, 0, 2, 0, 3, 0, 4]).unwrap();
        assert_eq!(frame.pixel_stride, 2);
    }
}
