//! Incomplete API level 4 host adapter. No recording data may be transferred.
use crate::astrobox::psys_host_v4::canopusconnect::Payload;
mod wire;
mod control;
mod receiver;
mod storage;
mod manifest;
mod transfer;
pub mod adapter;
use crate::exports::astrobox::psys_plugin_v4::{canopusconnect, event, event::EventType, lifecycle};

wit_bindgen::generate!({ path: "../astrobox-wit", world: "psys-world-v4-canopusconnect", generate_all });

struct DailyRecord;

impl event::Guest for DailyRecord {
    async fn on_event(_: EventType, _: String) -> String { String::new() }
    async fn on_ui_event(_: String, _: event::UiEvent, _: String) -> String { String::new() }
    async fn on_ui_render(_: String) {}
    async fn on_card_render(_: String) {}
}
impl canopusconnect::Guest for DailyRecord {
    async fn on_message(address: String, module: String, payload: Payload) {
        adapter::receive(&address, &module, payload);
    }
}
impl lifecycle::Guest for DailyRecord {
    async fn on_load() {}
}
export!(DailyRecord);
