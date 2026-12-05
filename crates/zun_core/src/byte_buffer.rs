/// Contiguous byte storage for ArrayBuffer-like runtime objects.
///
/// A fixed-length buffer carries `max == None`; a resizable buffer (ES2024
/// `new ArrayBuffer(n, { maxByteLength })`) carries `max == Some(cap)`, where
/// `cap` is the largest byte length [`Self::resize`] will grow to. The stored
/// `bytes` length is always the buffer's current byte length.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ByteBuffer {
    bytes: Vec<u8>,
    /// `Some(max)` for a resizable buffer, `None` for a fixed-length one.
    max: Option<usize>,
    /// Set once the buffer has been detached (its backing store moved out by
    /// `transfer`/`transferToFixedLength`). A detached buffer has byte length 0
    /// and rejects every further access, as ES2024 requires.
    detached: bool,
    /// Set for a `SharedArrayBuffer`. Zun runs one agent, so the bytes are
    /// not shared with anything; the flag is the brand that tells the two
    /// buffer kinds apart (`Object.prototype.toString`, `Atomics.wait`).
    shared: bool,
}

impl ByteBuffer {
    pub fn new(length: usize) -> Self {
        Self {
            bytes: vec![0; length],
            max: None,
            detached: false,
            shared: false,
        }
    }

    /// A resizable buffer of initial byte length `length` that can grow to at
    /// most `max`. Returns `None` when `length > max`, matching the TypeError
    /// the JS constructor throws for `maxByteLength < byteLength`.
    pub fn new_resizable(length: usize, max: usize) -> Option<Self> {
        (length <= max).then(|| Self {
            bytes: vec![0; length],
            max: Some(max),
            detached: false,
            shared: false,
        })
    }

    /// Build a buffer from an exact byte length and growth cap. The bytes are
    /// zero-initialized; `transfer` then copies the surviving prefix in. `max`
    /// is `Some(cap)` for a resizable destination, `None` for a fixed-length
    /// one. Returns `None` when `length` exceeds a resizable cap.
    pub fn with_capacity(length: usize, max: Option<usize>) -> Option<Self> {
        if let Some(cap) = max {
            if length > cap {
                return None;
            }
        }
        Some(Self {
            bytes: vec![0; length],
            max,
            detached: false,
            shared: false,
        })
    }

    /// Whether this buffer was created resizable. A detached buffer is never
    /// resizable.
    pub fn resizable(&self) -> bool {
        !self.detached && self.max.is_some()
    }

    /// Whether this buffer has been detached.
    /// Whether this is a `SharedArrayBuffer`.
    pub fn shared(&self) -> bool {
        self.shared
    }

    /// Brand this buffer as a `SharedArrayBuffer`.
    pub fn mark_shared(&mut self) {
        self.shared = true;
    }

    pub fn detached(&self) -> bool {
        self.detached
    }

    /// Detach the buffer: take its bytes and growth cap out, leaving a
    /// zero-length detached husk behind. Returns the former `(bytes, max)` so a
    /// `transfer` can rebuild them into the destination buffer. Detaching an
    /// already-detached buffer yields nothing.
    pub fn detach(&mut self) -> Option<(Vec<u8>, Option<usize>)> {
        if self.detached {
            return None;
        }
        self.detached = true;
        Some((std::mem::take(&mut self.bytes), self.max.take()))
    }

    /// `ArrayBuffer.prototype.maxByteLength`: the growth cap for a resizable
    /// buffer, or the current (fixed) byte length otherwise.
    pub fn max_byte_length(&self) -> usize {
        self.max.unwrap_or(self.bytes.len())
    }

    /// `ArrayBuffer.prototype.resize(newLength)`. Fails (returns `false`,
    /// leaving the buffer untouched) for a fixed-length buffer or when
    /// `new_length` exceeds `maxByteLength`. Growing zero-fills the new tail;
    /// shrinking preserves the surviving prefix.
    pub fn resize(&mut self, new_length: usize) -> bool {
        if self.detached {
            return false;
        }
        let Some(max) = self.max else {
            return false;
        };
        if new_length > max {
            return false;
        }
        self.bytes.resize(new_length, 0);
        true
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }
}

/// Read access to a run of bytes: the one interface the views and `DataView`s
/// are written against, so the same code serves a buffer whose bytes live in a
/// side table ([`ByteBuffer`]) and one whose bytes live inline in the heap
/// object ([`ByteSlice`]). A detached buffer presents an empty slice, so every
/// access on it fails the bounds check, as ES2024 requires.
pub trait Bytes {
    fn as_bytes(&self) -> &[u8];

    fn len(&self) -> usize {
        self.as_bytes().len()
    }
    fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
    fn get(&self, index: usize) -> Option<u8> {
        self.as_bytes().get(index).copied()
    }
    fn read_u16(&self, offset: usize) -> Option<u16> {
        let bytes = self.as_bytes().get(offset..offset.checked_add(2)?)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }
    fn read_u32(&self, offset: usize) -> Option<u32> {
        let bytes = self.as_bytes().get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().unwrap()))
    }
    fn read_f64(&self, offset: usize) -> Option<f64> {
        let bytes = self.as_bytes().get(offset..offset.checked_add(8)?)?;
        Some(f64::from_le_bytes(bytes.try_into().unwrap()))
    }
}

/// Write access on top of [`Bytes`]. Writes never change the length: a
/// resizable buffer grows through [`ByteBuffer::resize`], not through here.
pub trait BytesMut: Bytes {
    fn as_bytes_mut(&mut self) -> &mut [u8];

    fn set(&mut self, index: usize, value: u8) -> bool {
        let Some(slot) = self.as_bytes_mut().get_mut(index) else {
            return false;
        };
        *slot = value;
        true
    }
    fn write_u16(&mut self, offset: usize, value: u16) -> bool {
        self.write_le(offset, value.to_le_bytes())
    }
    fn write_u32(&mut self, offset: usize, value: u32) -> bool {
        self.write_le(offset, value.to_le_bytes())
    }
    fn write_f64(&mut self, offset: usize, value: f64) -> bool {
        self.write_le(offset, value.to_le_bytes())
    }
    #[doc(hidden)]
    fn write_le<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> bool {
        let Some(end) = offset.checked_add(N) else {
            return false;
        };
        match self.as_bytes_mut().get_mut(offset..end) {
            Some(window) => {
                window.copy_from_slice(&bytes);
                true
            }
            None => false,
        }
    }
}

/// Borrowed bytes living inline in a heap object's payload.
#[derive(Debug, Clone, Copy)]
pub struct ByteSlice<'a>(pub &'a [u8]);

/// Mutably borrowed bytes living inline in a heap object's payload.
#[derive(Debug)]
pub struct ByteSliceMut<'a>(pub &'a mut [u8]);

impl Bytes for ByteSlice<'_> {
    fn as_bytes(&self) -> &[u8] {
        self.0
    }
}
impl Bytes for ByteSliceMut<'_> {
    fn as_bytes(&self) -> &[u8] {
        self.0
    }
}
impl BytesMut for ByteSliceMut<'_> {
    fn as_bytes_mut(&mut self) -> &mut [u8] {
        self.0
    }
}
impl Bytes for ByteBuffer {
    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}
impl BytesMut for ByteBuffer {
    fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}
