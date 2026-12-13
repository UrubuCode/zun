//! What `zun:core`'s `hostHooks` lets a library see of the engine itself:
//! proxies, hidden keys, collections and the event loop.

use super::*;

impl Interp<'_> {
    pub(super) fn host_inspection(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            "proxyDetails" => {
                let Some(proxy) = args.first().and_then(object) else {
                    return Ok(Value::Void);
                };
                Ok(zun_gc::with_current_heap_mut(|heap| {
                    let parts = match (heap.proxy_target(proxy), heap.proxy_handler(proxy)) {
                        _ if heap.proxy_is_revoked(proxy) => [None, None],
                        (Some(target), handler) => [Some(target), handler],
                        (None, _) => return Value::Void,
                    };
                    let details = heap.alloc_array(2);
                    for (index, part) in parts.into_iter().enumerate() {
                        let value = part.map_or_else(zun_core::Any::null, |part| {
                            zun_core::Any::object(part.addr() as usize)
                        });
                        heap.array_set(details, index, value);
                    }
                    Value::Object(details)
                }))
            }
            "privateSymbol" => {
                let description = match args.first().map(unbox_arg).transpose()? {
                    None | Some(Value::Void) => String::new(),
                    Some(value) => self.dyn_to_string(&value)?,
                };
                let symbol =
                    zun_gc::with_current_heap_mut(|heap| heap.private_symbol_create(description));
                Ok(Value::Any(zun_core::Any::symbol(symbol)))
            }
            // Only a safepoint can collect: the `call.builtin` that runs this
            // is one, and does it as soon as the call is over.
            "collectGarbage" => {
                zun_gc::with_current_heap_mut(|heap| heap.request_collection());
                Ok(Value::Void)
            }
            "garbageCollections" => {
                let events = zun_gc::with_current_heap_mut(|heap| heap.take_collection_events());
                let millis = |duration: std::time::Duration| duration.as_secs_f64() * 1000.0;
                Ok(zun_gc::with_current_heap_mut(|heap| {
                    let list = heap.alloc_array(events.len());
                    for (index, event) in events.iter().enumerate() {
                        let entry = heap.alloc_array(3);
                        heap.array_set(entry, 0, zun_core::Any::bool(event.full));
                        let ago = millis(event.started.elapsed());
                        heap.array_set(entry, 1, zun_core::Any::float(ago));
                        heap.array_set(entry, 2, zun_core::Any::float(millis(event.duration)));
                        heap.array_set(list, index, zun_core::Any::object(entry.addr() as usize));
                    }
                    Value::Object(list)
                }))
            }
            "heapStatistics" => {
                let statistics = zun_gc::with_current_heap(|heap| {
                    [
                        heap.chunk_bytes() as f64,
                        heap.string_live_bytes() as f64,
                        heap.collection_count() as f64,
                    ]
                });
                Ok(numbers(&statistics))
            }
            "eventLoopMetrics" => {
                let timers = &self.async_state.timers;
                let metrics = [
                    timers.metrics.iterations as f64,
                    timers.metrics.idle.as_secs_f64() * 1000.0,
                    timers.metrics.tasks as f64,
                    timers.entries.len() as f64,
                ];
                Ok(numbers(&metrics))
            }
            _ => Err(RunError::BadToken),
        }
    }
}

/// An array of numbers.
fn numbers(values: &[f64]) -> Value {
    zun_gc::with_current_heap_mut(|heap| {
        let list = heap.alloc_array(values.len());
        for (index, value) in values.iter().enumerate() {
            heap.array_set(list, index, zun_core::Any::float(*value));
        }
        Value::Object(list)
    })
}
