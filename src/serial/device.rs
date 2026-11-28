use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::Error;
use crate::serial::protocol::HubCommand as Hub;

#[typekin::nominal(
    domain = 0..100,
    error = DialIndexError,
    with = [serde, from_str, display, ord, partial_ord, self_friend_rel],
)]
pub struct DialIndex(u8);

/// A dial's unique id: twelve bytes, written as 24 hex digits.
#[typekin::bytes(
    len = 12,
    error = DialUidError,
    with = [display, from_str, serde],
)]
pub struct DialUid([u8; 12]);

/// Hub-reported metadata text: at most 4096 bytes, without NUL. Longer
/// replies are rejected rather than truncated.
#[typekin::text(
    len = ..=4096,
    forbid = '\0',
    error = HubTextError,
    with = serde,
)]
pub struct HubText(String);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub build: HubText,
    pub firmware: HubText,
    pub hardware: HubText,
    pub protocol: HubText,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataFields {
    pub build: Option<HubText>,
    pub firmware: Option<HubText>,
    pub hardware: Option<HubText>,
    pub protocol: Option<HubText>,
}
impl MetadataFields {
    pub fn complete(&self) -> Option<Metadata> {
        Some(Metadata {
            build: self.build.clone()?,
            firmware: self.firmware.clone()?,
            hardware: self.hardware.clone()?,
            protocol: self.protocol.clone()?,
        })
    }
}

/// Reads the hub's device map: the indices it currently reports online.
pub(crate) fn online(
    tx: &mut crate::serial::transport::Transactions,
    deadline: std::time::Instant,
) -> Result<Vec<DialIndex>, Error> {
    let map = tx.query(Hub::Devices, &[], deadline)?;
    if map.len() > 100 || map.iter().any(|byte| *byte > 1) {
        return Err(Error::MalformedReply(
            "device map must contain at most 100 zero/one entries".into(),
        ));
    }
    map.iter()
        .enumerate()
        .filter(|(_, online)| **online == 1)
        .map(|(index, _)| {
            DialIndex::try_make(index as u8).map_err(|_| {
                Error::MalformedReply("device index outside bus domain".into())
            })
        })
        .collect()
}
/// Reads the UID behind each online index.
pub(crate) fn identify(
    tx: &mut crate::serial::transport::Transactions,
    indices: &[DialIndex],
    deadline: std::time::Instant,
) -> Result<std::collections::BTreeMap<DialUid, DialIndex>, Error> {
    let mut found = std::collections::BTreeMap::new();
    for &index in indices {
        let uid = read_uid(tx, index, deadline)?;
        if found.insert(uid, index).is_some() {
            return Err(Error::MalformedReply(
                "duplicate UID in device map".into(),
            ));
        }
    }
    Ok(found)
}
pub(crate) fn discover(
    tx: &mut crate::serial::transport::Transactions,
    deadline: std::time::Instant,
) -> Result<std::collections::BTreeMap<DialUid, DialIndex>, Error> {
    let indices = online(tx, deadline)?;
    identify(tx, &indices, deadline)
}
pub(crate) fn read_text(
    tx: &mut crate::serial::transport::Transactions,
    index: DialIndex,
    command: Hub,
    deadline: std::time::Instant,
) -> Result<HubText, Error> {
    let data = tx.query(command, &[index.raw()], deadline)?;
    let text = std::str::from_utf8(data)
        .map_err(|e| Error::MalformedReply(e.to_string()))?;
    HubText::try_from_str(text)
        .map_err(|e| Error::MalformedReply(e.to_string()))
}

pub(crate) fn read_uid(
    tx: &mut crate::serial::transport::Transactions,
    index: DialIndex,
    deadline: std::time::Instant,
) -> Result<DialUid, Error> {
    let bytes = tx.query(Hub::Uid, &[index.raw()], deadline)?;
    Ok(DialUid::from_bytes(bytes.try_into().map_err(|_| {
        Error::MalformedReply("UID reply must contain twelve bytes".into())
    })?))
}
