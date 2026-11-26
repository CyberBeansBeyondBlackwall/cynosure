//! Run-independent inbound mail. Planner and simulated actions use separate streams.
use cynosure_contract::{
    plugin::PluginRegistration,
    types::{Ports, Type},
};
use cynosure_plugin_channels::{Channels, CoreReader, PluginEndpoint};

use crate::Result;

pub const PLUGIN: &str = "mail";
pub const RECEIVED: &str = "received";
pub(crate) const INPUT_FIELDS: [&str; 8] = [
    "id",
    "received",
    "from_name",
    "from_email",
    "sender_role",
    "to",
    "subject",
    "body",
];

pub fn received_schema() -> Type {
    let fields: Ports = INPUT_FIELDS
        .into_iter()
        .chain(["source"])
        .map(|key| {
            (
                key.into(),
                if key == "received" {
                    Type::Time
                } else {
                    Type::Text
                },
            )
        })
        .collect();
    Type::Record(fields)
}

pub fn registration() -> PluginRegistration {
    PluginRegistration {
        plugin: PLUGIN.into(),
        nodes: vec![],
        events: [(RECEIVED.into(), received_schema())].into(),
    }
}

pub fn register(channels: &mut Channels) -> Result<PluginEndpoint> {
    Ok(channels.register(registration(), "mail/dispatch")?)
}

pub fn reader(channels: &Channels, consumer: impl Into<String>) -> Result<CoreReader> {
    Ok(channels.core_reader(PLUGIN, consumer)?)
}
