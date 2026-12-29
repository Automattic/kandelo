//! Kernel interpretation of the normal SDK grouped executable layout.
use crate::thread_slots::TlsLayout;
use wasm_posix_shared::Errno;
#[derive(Clone, Copy)]
pub(crate) struct Artifact { minimum: u32, maximum: u32, heap: u64, slots: Option<i32>, tls: TlsLayout, pub(crate) psync: bool }
impl Artifact {
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Errno> {
        let declared = wasm_artifact::grouped_memory::read_layout(bytes).map_err(|_| Errno::ENOEXEC)?;
        let (length, alignment) = wasm_artifact::launch_facts::read_launch_facts(bytes)
            .and_then(|facts| facts.tls)
            .unwrap_or((PAGE, 1));
        Ok(Self { minimum: declared.initial_pages, maximum: declared.maximum_pages,
            heap: wasm_artifact::read_heap_base(bytes).unwrap_or(u64::from(wasm_posix_shared::process_memory::FALLBACK_BRK_BASE)),
            slots: wasm_artifact::read_thread_slot_declaration(bytes),
            tls: TlsLayout::new(length, alignment).map_err(|_| Errno::ENOEXEC)?,
            psync: wasm_artifact::program_extensions::declares_psync(bytes) })
    }
}
const PAGE: u64 = 65536;

/// What a host gets to know, and what the program's threads need.
#[derive(Clone, Copy)]
pub(crate) struct Layout(pub(crate) [u64; 14], pub(crate) TlsLayout);
impl Layout {
    pub(crate) fn configured(artifact: Artifact, ceiling: u32, default_slots: u32) -> Result<Self, Errno> {
        use wasm_posix_shared::process_memory as M;
        let maximum = artifact.maximum.min(ceiling).min(crate::process_layout::MOST_PAGES);
        let minimum = artifact.minimum.max(M::DEFAULT_INITIAL_PAGES);
        let crate::process_layout::ControlArea { first_page: base, channel_page, end_page: end } =
            crate::process_layout::ControlArea::place(u64::from(minimum), artifact.heap)?;
        if end > u64::from(maximum) || maximum == 0 {
            return Err(Errno::ENOMEM);
        }
        let slots = u64::from(crate::process_layout::thread_limit(artifact.slots, default_slots)?);
        Ok(Self([
            end,
            u64::from(maximum),
            base * PAGE,
            end * PAGE,
            channel_page * PAGE,
            channel_page,
            end * PAGE,
            end * PAGE,
            u64::from(maximum) * PAGE,
            u64::from(maximum) * PAGE,
            end,
            end + u64::from(M::THREAD_SLOT_CHANNEL_PRIMARY_PAGE),
            end,
            slots,
        ], artifact.tls))
    }
}

#[cfg(test)]
impl Layout {
    pub(crate) fn artifact(bytes: &[u8], ceiling: u32) -> Result<Self, Errno> {
        Self::configured(Artifact::read(bytes)?, ceiling, wasm_posix_shared::process_memory::DEFAULT_THREAD_SLOTS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_program_in_a_group_gets_up_to_4_gib() {
        let mut artifact = Artifact::read(&crate::grouped_exec::tests::grouped(3)).unwrap();
        for (declared, allowed, end) in [(65_536, 65_536, 65_535), (65_536, 40_000, 40_000), (40_000, 65_536, 40_000)] {
            artifact.maximum = declared;
            let layout = Layout::configured(artifact, allowed, 73).unwrap();
            let mut proc = crate::process::Process::new(77);
            crate::group_place::install_for_test(&layout, &mut proc);
            assert_eq!(proc.memory.layout_metadata().max_addr, end * PAGE as usize);
        }
    }

    #[test]
    fn group_layout_preserves_embedder_defaults_and_artifact_ceilings() {
        let mut artifact = Artifact::read(&crate::grouped_exec::tests::grouped(3)).unwrap();
        artifact.maximum = 512;
        let inherited = Layout::configured(artifact, 1024, 73).unwrap();
        assert_eq!(inherited.0[1], 512);
        assert_eq!(inherited.0[13], 73);
        artifact.slots = Some(0);
        assert_eq!(Layout::configured(artifact, 1024, 73).unwrap().0[13], 0);
        artifact.slots = Some(-2);
        assert!(matches!(Layout::configured(artifact, 1024, 73), Err(Errno::ENOEXEC)));
    }
}
