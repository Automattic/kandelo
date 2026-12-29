use super::*;

struct Sink<'a> {
    output: Option<&'a mut [u8]>,
    start: usize,
    position: usize,
}

impl<'a> Sink<'a> {
    fn new(output: Option<&'a mut [u8]>, start: usize) -> Self {
        Self { output, start, position: 0 }
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        let end = self.position.checked_add(bytes.len()).ok_or(Errno::ERANGE)?;
        if let Some(output) = &mut self.output {
            let output_end = self.start.checked_add(output.len()).ok_or(Errno::ERANGE)?;
            let from = self.position.max(self.start);
            let to = end.min(output_end);
            if from < to {
                output[from - self.start..to - self.start].copy_from_slice(&bytes[from - self.position..to - self.position]);
            }
        }
        self.position = end;
        Ok(())
    }

    fn u32(&mut self, value: u32) -> Result<(), Errno> { self.put(&value.to_le_bytes()) }
    fn u64(&mut self, value: u64) -> Result<(), Errno> { self.put(&value.to_le_bytes()) }
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        self.u32(u32::try_from(bytes.len()).map_err(|_| Errno::EINVAL)?)?;
        self.put(bytes)
    }
}

struct LazyFile<'a> {
    path: &'a [u8],
    inode: u64,
    size: u64,
    archive: u32,
    source_path: &'a [u8],
    payload: &'a [u8],
    uri: &'a [u8],
    digest: &'a [u8],
}

impl LazyFile<'_> {
    fn put(&self, sink: &mut Sink<'_>) -> Result<(), Errno> {
        sink.bytes(self.path)?;
        sink.u64(self.inode)?;
        sink.u64(self.size)?;
        sink.u32(self.archive)?;
        for bytes in [self.source_path, self.payload, self.uri, self.digest] {
            sink.bytes(bytes)?;
        }
        Ok(())
    }
}

fn lazy(state: &mut RootfsState, sink: &mut Sink<'_>, file_count: u32) -> Result<u32, Errno> {
    sink.u32(file_count)?;
    sink.u32(u32::try_from(state.archives.len()).map_err(|_| Errno::EINVAL)?)?;
    let mut count = 0u32;
    image_build::visit_deferred(state.mounted().mount, |path, inode, file| {
        count = count.checked_add(1).ok_or(Errno::EINVAL)?;
        LazyFile {
            path,
            inode,
            size: file.size,
            archive: file.archive,
            source_path: file.source_path(),
            payload: &file.payload,
            uri: file.uri(),
            digest: &file.digest,
        }.put(sink)
    })?;
    lazy_archives(state, sink).map(|()| count)
}

fn lazy_archives(state: &RootfsState, sink: &mut Sink<'_>) -> Result<(), Errno> {
    for (id, archive) in &state.archives {
        sink.u32(*id)?;
        sink.u64(archive.size)?;
        sink.bytes(&archive.payload)?;
        sink.bytes(&archive.uri)?;
        sink.bytes(&archive.digest)?;
    }
    Ok(())
}

pub(super) fn serialize_lazy(output: Option<&mut [u8]>) -> Result<usize, Errno> {
    ROOTFS.with(|state| {
        let mut probe = Sink::new(None, 0);
        let files = lazy(state, &mut probe, 0)?;
        let length = probe.position;
        i32::try_from(length).map_err(|_| Errno::ERANGE)?;
        if let Some(output) = output {
            if output.len() < length { return Err(Errno::ERANGE); }
            let mut sink = Sink::new(Some(&mut output[..length]), 0);
            lazy(state, &mut sink, files)?;
        }
        Ok(length)
    })
}
