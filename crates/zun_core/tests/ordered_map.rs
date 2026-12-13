//! Tables whose entries are replaced, so that deleted ones pile up.

use zun_core::{Any, OrderedMap};

fn add(map: &mut OrderedMap, key: i64) {
    map.insert(Any::int(key), Any::int(key), key as u64, |it| it.as_int() == Some(key));
}

fn remove(map: &mut OrderedMap, key: i64) {
    assert!(map.remove(key as u64, |it| it.as_int() == Some(key)).is_some());
}

fn has(map: &OrderedMap, key: i64) -> bool {
    map.contains(key as u64, |it| it.as_int() == Some(key))
}

fn replace_all(live: i64, pinned: bool) {
    let mut map = OrderedMap::new();
    if pinned {
        map.pin();
    }
    (0..live).for_each(|key| add(&mut map, key));
    for round in 0..live * 20 {
        remove(&mut map, round);
        add(&mut map, round + live);
        assert!(!has(&map, round) && has(&map, round + live));
    }
    assert_eq!(map.len(), live as usize);
    let keys: Vec<_> = map.iter().filter_map(|(key, _)| key.as_int()).collect();
    assert_eq!(keys, (live * 20..live * 21).collect::<Vec<_>>());
}

#[test]
fn replacing_entries_always_ends() {
    for live in 1..70 {
        replace_all(live, false);
        replace_all(live, true);
    }
}

#[test]
fn a_pinned_table_can_be_cleared_and_filled_again() {
    let mut map = OrderedMap::new();
    map.pin();
    for round in 0..10 {
        (0..40).for_each(|key| add(&mut map, round * 40 + key));
        map.clear();
        assert!(map.is_empty());
    }
    add(&mut map, 1);
    assert!(has(&map, 1));
}
