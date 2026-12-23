//! `ArrayBuffer` storage: the fast-path/fallback split.
//!
//! A fixed-length buffer of up to `ARRAY_BUFFER_INLINE_MAX_BYTES` keeps its bytes
//! **inline** in the heap object (length word at slot 2, payload from slot 3; see
//! the rule beside `zun_core::ARRAY_BUFFER_LENGTH_SLOT`). A resizable buffer, and
//! a fixed one too large to inline, keeps a `ByteBuffer` in the `buffers` side
//! table, because an inline payload cannot grow in place. The length word's
//! `ARRAY_BUFFER_SIDE_TABLE` flag says which one an object is, so telling them
//! apart costs a bit test, not a hash probe.
//!
//! Every public method here answers identically for both representations; the
//! one place that branches is [`Heap::buffer_bytes`] / [`Heap::buffer_bytes_mut`]
//! plus the handful of operations that mutate state a `ByteBuffer` keeps in its
//! own fields (`resize`, `detach`, `shared`).

use super::{Heap, Obj};
use zun_core::{
    ByteBuffer, ByteSlice, ByteSliceMut, Bytes, BytesMut, ARRAY_BUFFER_DETACHED,
    ARRAY_BUFFER_INLINE_MAX_BYTES, ARRAY_BUFFER_LENGTH_MASK, ARRAY_BUFFER_LENGTH_SLOT,
    ARRAY_BUFFER_PAYLOAD_SLOT, ARRAY_BUFFER_SHARED, ARRAY_BUFFER_SIDE_TABLE,
};

/// The header id of an `ArrayBuffer`, computed once.
const ARRAY_BUFFER_ID: u32 = match zun_core::RuntimeKind::ArrayBuffer.builtin_id() {
    Some(id) => id,
    None => 0,
};

/// Read access to one buffer's bytes, whichever way it is stored. A detached
/// buffer presents no bytes, so every access on it fails its bounds check.
pub(crate) enum BufferBytes<'a> {
    Inline(ByteSlice<'a>),
    Table(&'a ByteBuffer),
}

impl Bytes for BufferBytes<'_> {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            BufferBytes::Inline(bytes) => bytes.as_bytes(),
            BufferBytes::Table(buffer) => buffer.as_bytes(),
        }
    }
}

pub(crate) enum BufferBytesMut<'a> {
    Inline(ByteSliceMut<'a>),
    Table(&'a mut ByteBuffer),
}

impl Bytes for BufferBytesMut<'_> {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            BufferBytesMut::Inline(bytes) => bytes.as_bytes(),
            BufferBytesMut::Table(buffer) => buffer.as_bytes(),
        }
    }
}

impl BytesMut for BufferBytesMut<'_> {
    #[inline]
    fn as_bytes_mut(&mut self) -> &mut [u8] {
        match self {
            BufferBytesMut::Inline(bytes) => bytes.as_bytes_mut(),
            BufferBytesMut::Table(buffer) => buffer.as_bytes_mut(),
        }
    }
}

/// Byte length encoded in an inline buffer's length word.
#[inline]
fn inline_len(word: u64) -> usize {
    if word & ARRAY_BUFFER_DETACHED != 0 {
        0
    } else {
        (word & ARRAY_BUFFER_LENGTH_MASK) as usize
    }
}

impl Heap {
    /// The length word of `object` when it is an `ArrayBuffer`, `None` for any
    /// other object. The kind is read from the header, so a non-buffer (or a
    /// slot reused by another kind) answers `None` just as a missing table
    /// entry used to.
    #[inline]
    pub(super) fn buffer_word(&self, object: Obj) -> Option<u64> {
        let addr = object.addr();
        if addr.is_null() || object.type_rid() != ARRAY_BUFFER_ID {
            return None;
        }
        Some(unsafe { *addr.add(ARRAY_BUFFER_LENGTH_SLOT) })
    }

    #[inline]
    fn set_buffer_word(&mut self, object: Obj, word: u64) {
        unsafe { *object.addr().add(ARRAY_BUFFER_LENGTH_SLOT) = word }
    }

    /// The bytes of `object`, `None` when it is not a buffer.
    #[inline]
    pub(crate) fn buffer_bytes(&self, object: Obj) -> Option<BufferBytes<'_>> {
        let word = self.buffer_word(object)?;
        if word & ARRAY_BUFFER_SIDE_TABLE != 0 {
            return self
                .buffers
                .get(&(object.addr() as usize))
                .map(BufferBytes::Table);
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(
                object.addr().add(ARRAY_BUFFER_PAYLOAD_SLOT) as *const u8,
                inline_len(word),
            )
        };
        Some(BufferBytes::Inline(ByteSlice(bytes)))
    }

    #[inline]
    pub(crate) fn buffer_bytes_mut(&mut self, object: Obj) -> Option<BufferBytesMut<'_>> {
        let word = self.buffer_word(object)?;
        if word & ARRAY_BUFFER_SIDE_TABLE != 0 {
            return self
                .buffers
                .get_mut(&(object.addr() as usize))
                .map(BufferBytesMut::Table);
        }
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                object.addr().add(ARRAY_BUFFER_PAYLOAD_SLOT) as *mut u8,
                inline_len(word),
            )
        };
        Some(BufferBytesMut::Inline(ByteSliceMut(bytes)))
    }

    pub fn buffer_len(&self, object: Obj) -> Option<usize> {
        self.buffer_bytes(object).map(|bytes| bytes.len())
    }

    /// Allocates a fixed-length `ArrayBuffer` of `length` zeroed bytes: inline
    /// when it fits `ARRAY_BUFFER_INLINE_MAX_BYTES`, in the side table otherwise.
    pub fn alloc_buffer(&mut self, length: usize) -> Obj {
        if length > ARRAY_BUFFER_INLINE_MAX_BYTES {
            return self.alloc_table_buffer(ByteBuffer::new(length));
        }
        let payload = zun_core::array_buffer_payload_slots(length);
        let object = self.alloc_with_payload(0, zun_core::RuntimeKind::ArrayBuffer, 0, payload);
        // The allocator hands the payload out zeroed; only the length word is set.
        self.set_buffer_word(object, length as u64);
        object
    }

    /// A buffer whose bytes live in the side table. Its object still carries the
    /// length word (with the side-table flag and no length), so the layout rule
    /// holds for every `ArrayBuffer`.
    fn alloc_table_buffer(&mut self, buffer: ByteBuffer) -> Obj {
        let object = self.alloc_with_payload(0, zun_core::RuntimeKind::ArrayBuffer, 0, 1);
        self.set_buffer_word(object, ARRAY_BUFFER_SIDE_TABLE);
        self.buffers.insert(object.addr() as usize, buffer);
        object
    }

    /// Allocates a resizable `ArrayBuffer` of `length` bytes growable to
    /// `max`. `None` when `length > max` (the constructor's `TypeError`).
    pub fn alloc_resizable_buffer(&mut self, length: usize, max: usize) -> Option<Obj> {
        let buffer = ByteBuffer::new_resizable(length, max)?;
        Some(self.alloc_table_buffer(buffer))
    }

    /// `ArrayBuffer.prototype.maxByteLength`.
    pub fn buffer_max_byte_length(&self, object: Obj) -> Option<usize> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => self
                .buffers
                .get(&(object.addr() as usize))
                .map(ByteBuffer::max_byte_length),
            word => Some(inline_len(word)),
        }
    }

    /// `ArrayBuffer.prototype.resizable`. An inline buffer is fixed-length by
    /// construction.
    pub fn buffer_resizable(&self, object: Obj) -> Option<bool> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => self
                .buffers
                .get(&(object.addr() as usize))
                .map(ByteBuffer::resizable),
            _ => Some(false),
        }
    }

    /// `ArrayBuffer.prototype.resize(newLength)`. Outstanding typed-array and
    /// `DataView` windows are not walked: each re-resolves against the new
    /// length on its next access, so nothing here has to touch them. An inline
    /// buffer cannot resize, which is `false`, exactly what a fixed-length
    /// `ByteBuffer` answers.
    pub fn buffer_resize(&mut self, object: Obj, new_length: usize) -> Option<bool> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => Some(
                self.buffers
                    .get_mut(&(object.addr() as usize))?
                    .resize(new_length),
            ),
            _ => Some(false),
        }
    }

    /// Whether `object` is a `SharedArrayBuffer`.
    pub fn buffer_shared(&self, object: Obj) -> Option<bool> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => self
                .buffers
                .get(&(object.addr() as usize))
                .map(ByteBuffer::shared),
            word => Some(word & ARRAY_BUFFER_SHARED != 0),
        }
    }

    /// Brand `object` as a `SharedArrayBuffer`. `None` when it is no buffer.
    pub fn buffer_mark_shared(&mut self, object: Obj) -> Option<()> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => self
                .buffers
                .get_mut(&(object.addr() as usize))
                .map(ByteBuffer::mark_shared),
            word => {
                self.set_buffer_word(object, word | ARRAY_BUFFER_SHARED);
                Some(())
            }
        }
    }

    /// `ArrayBuffer.prototype.detached`.
    pub fn buffer_detached(&self, object: Obj) -> Option<bool> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => self
                .buffers
                .get(&(object.addr() as usize))
                .map(ByteBuffer::detached),
            word => Some(word & ARRAY_BUFFER_DETACHED != 0),
        }
    }

    /// Takes a buffer's bytes and growth cap out, leaving it detached. `None`
    /// when it is not a buffer or is already detached.
    fn buffer_detach(&mut self, object: Obj) -> Option<(Vec<u8>, Option<usize>)> {
        match self.buffer_word(object)? {
            word if word & ARRAY_BUFFER_SIDE_TABLE != 0 => {
                self.buffers.get_mut(&(object.addr() as usize))?.detach()
            }
            word => {
                if word & ARRAY_BUFFER_DETACHED != 0 {
                    return None;
                }
                let bytes = self.buffer_bytes(object)?.as_bytes().to_vec();
                // The payload slots stay allocated (an object cannot shrink in
                // place); scrub them so a detached buffer retains no data.
                if let Some(BufferBytesMut::Inline(mut slice)) = self.buffer_bytes_mut(object) {
                    slice.as_bytes_mut().fill(0);
                }
                self.set_buffer_word(object, ARRAY_BUFFER_DETACHED | (word & ARRAY_BUFFER_SHARED));
                Some((bytes, None))
            }
        }
    }

    /// `ArrayBuffer.prototype.transfer(newLength?)` /
    /// `transferToFixedLength(newLength?)`. Detaches `source` and moves its
    /// bytes into a freshly allocated buffer of `new_length` bytes (the source
    /// length when `new_length` is `None`), preserving the surviving prefix.
    /// `fixed` forces a fixed-length destination (`transferToFixedLength`);
    /// otherwise the destination keeps the source's resizability and growth
    /// cap. Returns `None` (a runtime error) when the source is already
    /// detached, is not a buffer, or the destination would exceed its cap.
    pub fn buffer_transfer(
        &mut self,
        source: Obj,
        new_length: Option<usize>,
        fixed: bool,
    ) -> Option<Obj> {
        // Refused before detaching: a length over the cap leaves the source
        // usable.
        if !fixed
            && self.buffer_resizable(source) == Some(true)
            && new_length.is_some_and(|len| Some(len) > self.buffer_max_byte_length(source))
        {
            return None;
        }
        let (old_bytes, old_max) = self.buffer_detach(source)?;
        let target_len = new_length.unwrap_or(old_bytes.len());
        let max = if fixed { None } else { old_max };
        let copy = target_len.min(old_bytes.len());
        // Allocation may move objects, so nothing here holds a managed address
        // across it.
        if max.is_none() && target_len <= ARRAY_BUFFER_INLINE_MAX_BYTES {
            let object = self.alloc_buffer(target_len);
            if let Some(BufferBytesMut::Inline(mut slice)) = self.buffer_bytes_mut(object) {
                slice.as_bytes_mut()[..copy].copy_from_slice(&old_bytes[..copy]);
            }
            return Some(object);
        }
        let mut buffer = ByteBuffer::with_capacity(target_len, max)?;
        buffer.as_bytes_mut()[..copy].copy_from_slice(&old_bytes[..copy]);
        Some(self.alloc_table_buffer(buffer))
    }

    pub fn buffer_get(&self, object: Obj, index: usize) -> Option<u8> {
        self.buffer_bytes(object)?.get(index)
    }

    pub fn buffer_set(&mut self, object: Obj, index: usize, value: u8) -> Option<bool> {
        Some(self.buffer_bytes_mut(object)?.set(index, value))
    }

    pub fn buffer_read_u32(&self, object: Obj, offset: usize) -> Option<u32> {
        self.buffer_bytes(object)?.read_u32(offset)
    }

    pub fn buffer_write_u32(&mut self, object: Obj, offset: usize, value: u32) -> Option<bool> {
        Some(self.buffer_bytes_mut(object)?.write_u32(offset, value))
    }

    pub fn buffer_read_f64(&self, object: Obj, offset: usize) -> Option<f64> {
        self.buffer_bytes(object)?.read_f64(offset)
    }

    pub fn buffer_write_f64(&mut self, object: Obj, offset: usize, value: f64) -> Option<bool> {
        Some(self.buffer_bytes_mut(object)?.write_f64(offset, value))
    }

    /// Copy `[begin, end)` of `object` into a freshly allocated buffer.
    ///
    /// `ArrayBuffer.prototype.slice` copies rather than aliasing, so the two
    /// buffers are independent afterwards. Out-of-range and inverted ranges
    /// clamp to an empty result, as they do in JS, rather than failing.
    pub fn buffer_slice(&mut self, object: Obj, begin: usize, end: usize) -> Option<Obj> {
        let source = self.buffer_bytes(object)?;
        let length = source.len();
        let begin = begin.min(length);
        let end = end.min(length).max(begin);
        let bytes: Vec<u8> = source.as_bytes()[begin..end].to_vec();

        // Allocating may move objects, so nothing read above may be held
        // across this call as an address.
        let copy = self.alloc_buffer(bytes.len());
        if let Some(mut destination) = self.buffer_bytes_mut(copy) {
            destination.as_bytes_mut().copy_from_slice(&bytes);
        }
        Some(copy)
    }

    pub fn buffer_view(
        &self,
        object: Obj,
        offset: usize,
        length: usize,
    ) -> Option<zun_core::ByteView> {
        zun_core::ByteView::new(self.buffer_len(object)?, offset, length)
    }

    pub fn data_view(
        &self,
        object: Obj,
        offset: usize,
        length: usize,
    ) -> Option<zun_core::DataView> {
        zun_core::DataView::new(self.buffer_len(object)?, offset, length)
    }

    pub fn data_view_read_u16(
        &self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        little_endian: bool,
    ) -> Option<u16> {
        view.get_u16(
            &self.buffer_bytes(object)?,
            offset,
            little_endian,
        )
    }

    pub fn data_view_write_u16(
        &mut self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        value: u16,
        little_endian: bool,
    ) -> Option<bool> {
        Some(view.set_u16(
            &mut self.buffer_bytes_mut(object)?,
            offset,
            value,
            little_endian,
        ))
    }

    pub fn data_view_read_u32(
        &self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        little_endian: bool,
    ) -> Option<u32> {
        view.get_u32(
            &self.buffer_bytes(object)?,
            offset,
            little_endian,
        )
    }

    pub fn data_view_write_u32(
        &mut self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        value: u32,
        little_endian: bool,
    ) -> Option<bool> {
        Some(view.set_u32(
            &mut self.buffer_bytes_mut(object)?,
            offset,
            value,
            little_endian,
        ))
    }

    pub fn data_view_read_f64(
        &self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        little_endian: bool,
    ) -> Option<f64> {
        view.get_f64(
            &self.buffer_bytes(object)?,
            offset,
            little_endian,
        )
    }

    pub fn data_view_write_f64(
        &mut self,
        object: Obj,
        view: zun_core::DataView,
        offset: usize,
        value: f64,
        little_endian: bool,
    ) -> Option<bool> {
        Some(view.set_f64(
            &mut self.buffer_bytes_mut(object)?,
            offset,
            value,
            little_endian,
        ))
    }

    pub fn buffer_view_read_u32(
        &self,
        object: Obj,
        view: zun_core::ByteView,
        offset: usize,
    ) -> Option<u32> {
        view.read_u32(&self.buffer_bytes(object)?, offset)
    }

    pub fn buffer_view_write_u32(
        &mut self,
        object: Obj,
        view: zun_core::ByteView,
        offset: usize,
        value: u32,
    ) -> Option<bool> {
        Some(view.write_u32(
            &mut self.buffer_bytes_mut(object)?,
            offset,
            value,
        ))
    }

    pub fn buffer_view_read_u8(
        &self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
    ) -> Option<u8> {
        view.read_u8(&self.buffer_bytes(object)?, index)
    }

    pub fn buffer_view_write_u8(
        &mut self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
        value: u8,
    ) -> Option<bool> {
        Some(view.write_u8(
            &mut self.buffer_bytes_mut(object)?,
            index,
            value,
        ))
    }

    pub fn buffer_view_read_u16(
        &self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
    ) -> Option<u16> {
        view.read_u16(&self.buffer_bytes(object)?, index)
    }

    pub fn buffer_view_write_u16(
        &mut self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
        value: u16,
    ) -> Option<bool> {
        Some(view.write_u16(
            &mut self.buffer_bytes_mut(object)?,
            index,
            value,
        ))
    }

    pub fn buffer_view_read_f64(
        &self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
    ) -> Option<f64> {
        view.read_f64(&self.buffer_bytes(object)?, index)
    }

    pub fn buffer_view_write_f64(
        &mut self,
        object: Obj,
        view: zun_core::TypedArrayView,
        index: usize,
        value: f64,
    ) -> Option<bool> {
        Some(view.write_f64(
            &mut self.buffer_bytes_mut(object)?,
            index,
            value,
        ))
    }
}
