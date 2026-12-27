//! One secret in the GNOME Keyring, over D-Bus (the Secret Service interface).
//!
//! It goes into the part of the keyring that is only in memory and ends with the
//! session: the other part can be a file on the disk without a password.

use std::collections::HashMap;

use serde_json::Value;
use zbus::{Connection, OwnedObjectPath, Variant};

const KEYRING: &str = "org.freedesktop.secrets";
const PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";

/// Session, parameters, value, content type.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([("xdg:schema", "io.github.lucarlig.omeetingbar"), ("kind", "access")])
}

async fn open_session(bus: &Connection) -> zbus::Result<OwnedObjectPath> {
    // "plain": the session bus hands a message only to the program it is for.
    let answer = bus
        .call_method(Some(KEYRING), PATH, Some(SERVICE), "OpenSession", &("plain", Variant::from("")))
        .await?;
    let (_, session): (zbus::OwnedVariant, OwnedObjectPath) = answer.body().deserialize()?;
    Ok(session)
}

/// Null when there is none.
pub async fn load(bus: &Connection) -> zbus::Result<Value> {
    let answer = bus.call_method(Some(KEYRING), PATH, Some(SERVICE), "SearchItems", &(attributes(),)).await?;
    let (open, _locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = answer.body().deserialize()?;
    let Some(item) = open.first() else { return Ok(Value::Null) };
    let session = open_session(bus).await?;
    let answer = bus.call_method(Some(KEYRING), item, Some(ITEM), "GetSecret", &(session,)).await?;
    let (secret,): (Secret,) = answer.body().deserialize()?;
    Ok(serde_json::from_slice(&secret.2).unwrap_or_default())
}

/// Takes the place of the one before. Does nothing in a keyring without a part
/// in memory.
pub async fn store(bus: &Connection, value: &Value) -> zbus::Result<()> {
    let answer = bus.call_method(Some(KEYRING), PATH, Some(SERVICE), "ReadAlias", &("session",)).await?;
    let collection: OwnedObjectPath = answer.body().deserialize()?;
    if collection.as_str() == "/" {
        return Ok(());
    }
    let session = open_session(bus).await?;
    let secret: Secret = (session, Vec::new(), value.to_string().into_bytes(), "application/json".into());
    let properties = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Variant::from("OMeetingBar: access to Google Calendar")),
        ("org.freedesktop.Secret.Item.Attributes", Variant::from(attributes())),
    ]);
    bus.call_method(Some(KEYRING), &collection, Some(COLLECTION), "CreateItem", &(properties, secret, true))
        .await?;
    Ok(())
}
