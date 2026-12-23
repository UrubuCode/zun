//! The `compression` natives behind `CompressionStream` and
//! `DecompressionStream`; the codecs themselves are in `zun_core::compression`.

use super::*;

/// The bytes of a BufferSource: an `ArrayBuffer`, or a typed array or
/// `DataView` over one. `None` for anything else, including shared memory.
fn buffer_source_bytes(value: &Value) -> Option<Vec<u8>> {
    let source = object(value)?;
    zun_gc::with_current_heap(|heap| {
        let (buffer, offset, length) = if let Some(buffer) = heap.typed_array_buffer(source) {
            (
                buffer,
                heap.typed_array_byte_offset(source)?,
                heap.typed_array_byte_len(source)?,
            )
        } else if let Some(buffer) = heap.data_view_buffer(source) {
            (
                buffer,
                heap.data_view_byte_offset(source)?,
                heap.data_view_byte_len(source)?,
            )
        } else {
            (source, 0, heap.buffer_len(source)?)
        };
        if heap.buffer_shared(buffer) == Some(true) {
            return None;
        }
        (offset..offset + length)
            .map(|index| heap.buffer_get(buffer, index))
            .collect()
    })
}

impl<'a> Interp<'a> {
    pub(super) fn col_compression(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Value, RunError> {
        let bytes = if name == "compressionChunk" {
            let chunk = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
            match buffer_source_bytes(&chunk) {
                Some(bytes) => bytes,
                None => {
                    return Err(self.compression_type_error(
                        "The chunk must be an ArrayBuffer or ArrayBufferView",
                    ))
                }
            }
        } else {
            let Value::Str(format) = unbox_arg(args.first().ok_or(RunError::BadToken)?)? else {
                return Err(RunError::BadToken);
            };
            let chunks = unbox_arg(args.get(1).ok_or(RunError::BadToken)?)?;
            let chunks = object(&chunks).ok_or(RunError::BadToken)?;
            let count = zun_gc::with_current_heap(|heap| heap.array_len(chunks))
                .ok_or(RunError::BadToken)?;
            let mut input = Vec::new();
            for index in 0..count {
                let chunk = zun_gc::with_current_heap(|heap| heap.array_get(chunks, index))
                    .ok_or(RunError::BadToken)?;
                let chunk = buffer_source_bytes(&Value::Any(chunk)).ok_or(RunError::BadToken)?;
                input.extend_from_slice(&chunk);
            }
            let result = if name == "compressionCompress" {
                zun_core::compression::compress(&format, &input)
            } else {
                zun_core::compression::decompress(&format, &input)
            };
            match result {
                Ok(bytes) => bytes,
                Err(error) => return Err(self.compression_type_error(&error.to_string())),
            }
        };
        // A plain `Uint8Array`, deliberately without the Node `Buffer` brand.
        zun_gc::with_current_heap_mut(|heap| {
            let buffer = heap.alloc_buffer(bytes.len());
            for (index, byte) in bytes.iter().enumerate() {
                heap.buffer_set(buffer, index, *byte);
            }
            heap.alloc_typed_array(buffer, 0, bytes.len(), zun_core::TypedElement::U8)
        })
        .map(Value::Object)
        .ok_or(RunError::BadToken)
    }

    fn compression_type_error(&mut self, message: &str) -> RunError {
        match self.new_error_object("TypeError", message) {
            Some(error) => RunError::Thrown(Value::Object(error)),
            None => RunError::Native(format!("TypeError: {message}")),
        }
    }
}
