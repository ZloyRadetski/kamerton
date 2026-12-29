//! Разбор ответов InnerTube. Незнакомый элемент пропускаем, `ServiceChanged` — только
//! когда непонятна вся страница.

mod items;
mod pages;

pub(crate) use items::mid;
pub(crate) use pages::*;

use serde_json::Value;

/// Первое поле с таким именем где угодно внутри: обёртки YouTube меняет чаще, чем сами блоки.
pub(crate) fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(key).or_else(|| map.values().find_map(|v| find(v, key))),
        Value::Array(list) => list.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

pub(crate) fn find_all<'a>(value: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if k == key {
                    out.push(v);
                } else {
                    find_all(v, key, out);
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|v| find_all(v, key, out)),
        _ => {}
    }
}

pub(crate) fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Текст из `{"runs": [...]}` или `{"simpleText": ...}`.
pub(crate) fn text(value: &Value) -> String {
    match value.get("runs") {
        Some(runs) => array(runs).iter().filter_map(|r| r["text"].as_str()).collect(),
        None => value["simpleText"].as_str().unwrap_or_default().to_owned(),
    }
}
