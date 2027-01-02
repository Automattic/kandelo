//! The section that names a program's fork sinks.
use super::*;
use anyhow::Context;

/// `kandelo.wpk_fork.boundaries`: "KFSB", u16 version 2, u16 0, u32 count,
/// then the activation ordinal of each sink as a u32. None without sinks.
///
/// WHY a host needs it: the frames above a sink are never captured, so it must
/// refuse a child rooted there whose outermost frame returns.
pub(super) fn descriptor(
    boundaries: &BTreeSet<u32>,
    activations: &NativeActivations<'_>,
    budget: usize,
) -> Result<Option<Vec<u8>>> {
    if boundaries.is_empty() {
        return Ok(None);
    }
    ensure!(
        boundaries.len() <= budget.saturating_sub(12) / 128,
        "fork sinks exceed metadata budget"
    );
    let mut data = b"KFSB\x02\0\0\0".to_vec();
    data.extend_from_slice(&u32::try_from(boundaries.len())?.to_le_bytes());
    for &function in boundaries {
        let entry = activations.entry(function).context("sink boundary lacks an activation")?;
        data.extend_from_slice(&entry.ordinal.to_le_bytes());
    }
    Ok(Some(data))
}
