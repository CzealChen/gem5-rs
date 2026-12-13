use super::RunError;
use crate::memory::SystemState;
use sha2::{Digest, Sha256};

const FORMAT: &[u8] = b"gem5-rs\0\x01";

pub(super) fn encode(identity: &[u8; 32], state: &SystemState) -> Result<Vec<u8>, RunError> {
    let mut bytes = FORMAT.to_vec();
    bytes.extend_from_slice(identity);
    serde_json::to_writer(&mut bytes, state).map_err(|source| RunError::Encode { source })?;
    bytes.extend_from_slice(&Sha256::digest(&bytes));
    Ok(bytes)
}

pub(super) fn decode(identity: &[u8; 32], bytes: &[u8]) -> Result<SystemState, RunError> {
    let (body, checksum) = bytes
        .split_last_chunk::<32>()
        .ok_or_else(|| "truncated checkpoint".to_string())?;
    let payload = body
        .strip_prefix(FORMAT)
        .ok_or_else(|| "unsupported checkpoint format".to_string())?;
    if Sha256::digest(body)[..] != checksum[..] {
        return Err("checkpoint checksum mismatch".to_string().into());
    }
    let payload = payload
        .strip_prefix(identity)
        .ok_or_else(|| "checkpoint configuration or ELF mismatch".to_string())?;
    serde_json::from_slice(payload).map_err(|e| format!("invalid checkpoint: {e}").into())
}
