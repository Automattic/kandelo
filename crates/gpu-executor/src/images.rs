//! EGLImages of GL objects (stream version 19, Rust GPU slice 5 Task 12).
//!
//! Ownership: an image is device storage the executor names by a key of
//! its own (`GlImage`), which no stream ever sees. The storage itself is
//! a platform object of one context: a texture's image (a 2D level or a
//! cube face's) or a renderbuffer. The backend keeps that object alive
//! while the image, the source object or any sibling holds it; this
//! module keeps the executor's side: which context names which image,
//! what each object is to an image, and the offers between contexts.
//!
//! Why a handshake: the executor does not know which process owns a
//! context, so no stream may name a device-wide image. Each context names
//! images in a table of its own. An image reaches another context only by
//! an `ImageExport` in a context that holds it, naming the exact receiving
//! context, and the matching `ImageImport` (from, to, image) in that
//! context. The kernel runs a submit only for its context's owner, so
//! each half is authenticated to its owner and only the two owners
//! together alias an image; a process can only ever offer its own. Offers
//! are purged when either end is destroyed or faults (context ids are
//! reused), and capped per offering context (`img::MAX_OFFERS`), so the
//! offerer pays and no one can fill another context's slots.
//!
//! An export to a context that is not live records nothing and succeeds,
//! and an import with no matching offer (the exporter faulted first, say)
//! does not fault the importer: its entry is a dead image, whose siblings get
//! zero storage of the size and format the import records, as a sibling
//! of a BO with no storage does (Task 7 review M2). One context's fault
//! never faults another.
//!
//! GL-object images have no BO: nothing is listed for them (ruling F19),
//! and nothing they hold enters a run's zero-on-fault set (ruling G4).
//! A faulted run's writes into one are left: the image is reachable only
//! by its own process, and the other G4 guards keep another process's
//! objects out of what the run wrote.

use super::*;
use kgpu_stream::{ImageDesc, img};
pub(crate) use kgpu_stream::img::{renderbuffer_format, texture_pair};

/// One device image (`Executor::gl_images`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlImage {
    /// Table entries in every context and outstanding offers that name it.
    pub refs: u32,
    pub desc: ImageDesc,
    /// Where its storage is: a texture's image of `face` and `level`
    /// (`img::TEXTURE`), a renderbuffer (`img::RENDERBUFFER`), or a color
    /// renderbuffer moved into a texture at creation (`migrated`).
    pub kind: u32,
    pub face: u32,
    pub level: i32,
    pub migrated: bool,
    /// The backend holds its storage; false for a dead import.
    pub stored: bool,
}

impl GlImage {
    /// The storage is a 2D texture's level 0, which a texture sibling can
    /// share (WebGL 2 has no texture views: a cube face or another level
    /// cannot be sampled as a 2D texture).
    pub fn texture_sibling_ok(&self) -> bool {
        self.migrated
            || (self.kind == img::TEXTURE && self.face == tex::TEXTURE_2D && self.level == 0)
            || (!self.stored && texture_pair(&self.desc).is_some())
    }
}

/// An offer of context `from`'s image `image` (device `key`) to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub from: u32,
    pub to: u32,
    pub image: u32,
    pub key: u32,
}

/// What an object is to an image: its source, or a sibling made from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Source(u32),
    Sibling(u32),
}

/// A context's image table (name -> key) and its objects' roles, keyed by
/// (`fb::TEXTURE` or `fb::RENDERBUFFER`, name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ContextImages {
    pub names: BTreeMap<u32, u32>,
    pub roles: BTreeMap<(u32, u32), Role>,
}

impl ContextImages {
    pub fn len(&self) -> usize {
        self.names.len() + self.roles.len()
    }
}

/// A color renderbuffer format, which `ImageCreate` moves into a texture.
fn color_renderbuffer(format: u32) -> bool {
    !matches!(format, fb::DEPTH_COMPONENT16 | fb::STENCIL_INDEX8)
}

/// `desc` describes storage a texture (`texture` true) or a renderbuffer
/// can have: a positive size within the limits and a known format.
fn check_desc(desc: &ImageDesc, max: i32) -> Result<(), i32> {
    if !(1..=max).contains(&desc.width) || !(1..=max).contains(&desc.height) {
        return Err(EINVAL);
    }
    // Every renderbuffer format and texture pair the executor stores
    // makes an image (stream version 23), red, red-green and half-float
    // ones included: the image's storage is the object's own, and its
    // zero storage and kept copies take the stored format
    // (`tex::executor_format`).
    let known = if desc.type_ == 0 {
        fb::RENDERBUFFER_FORMATS.contains(&desc.format)
    } else {
        tex::bytes_per_pixel(desc.format, desc.type_).is_some()
    };
    if known { Ok(()) } else { Err(EINVAL) }
}

/// What planning keeps for images (stream version 19): the context's
/// table and roles as the stream leaves them, and the device effects to
/// apply once the stream has run.
pub(crate) struct ImagePlan<'a> {
    pub table: Cow<'a, ContextImages>,
    /// The next device key to try.
    pub next_key: u32,
    /// Images the stream makes (created, or dead imports), refs 0.
    pub created: Vec<(u32, GlImage)>,
    /// Reference changes, in stream order.
    pub refs: Vec<(u32, i32)>,
    /// Indices into `Executor::offers` the stream's imports take.
    pub taken: Vec<usize>,
    /// Offers the stream makes.
    pub offers: Vec<Offer>,
    /// The key each image command names, by its index in the planned
    /// commands.
    pub resolved: Vec<(usize, u32)>,
    /// The texture the last `TextureOrphan` gave fresh storage, while only
    /// `TextureKeep`s of it follow.
    pub orphan: Option<u32>,
    /// Indices of the `TextureFromImage` and `TextureFromBo` commands whose
    /// texture was an image's source just before: if the sibling gets zero
    /// storage (a dead image, a BO with no storage), the source must first
    /// move to fresh storage, or the zeros would land in the image's
    /// shared storage (Task 12 review M1).
    pub sources: Vec<usize>,
}

/// The device side planning reads.
pub(crate) struct Device<'a> {
    pub images: &'a BTreeMap<u32, GlImage>,
    pub offers: &'a [Offer],
    /// The contexts that are live, other than lost ones.
    pub live: &'a dyn Fn(u32) -> bool,
}

impl ImagePlan<'_> {
    fn image(&self, device: &Device<'_>, key: u32) -> Option<GlImage> {
        device.images.get(&key).copied().or_else(|| self.created.iter().find(|(k, _)| *k == key).map(|(_, i)| *i))
    }

    fn new_key(&mut self, device: &Device<'_>) -> Result<u32, i32> {
        // At most every context's table and offers are live, far below
        // 2^32, so a free key is found.
        loop {
            let key = self.next_key;
            self.next_key = self.next_key.wrapping_add(1).max(1);
            if !device.images.contains_key(&key) && !self.created.iter().any(|(k, _)| *k == key) {
                return Ok(key);
            }
        }
    }

    fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), i32> {
        list.try_reserve(1).map_err(|_| ENOMEM)?;
        list.push(item);
        Ok(())
    }

    fn free_name(&self, image: u32) -> Result<(), i32> {
        if image == 0 {
            return Err(EINVAL);
        }
        if self.table.names.contains_key(&image) {
            return Err(EEXIST);
        }
        if self.table.names.len() >= img::MAX_IMAGES {
            return Err(ENOSPC);
        }
        Ok(())
    }

    fn named(&self, image: u32) -> Result<u32, i32> {
        self.table.names.get(&image).copied().ok_or(ENOENT)
    }

    fn set_role(&mut self, object: (u32, u32), role: Option<Role>) {
        if self.table.roles.get(&object).copied() != role {
            match role {
                Some(role) => self.table.to_mut().roles.insert(object, role),
                None => self.table.to_mut().roles.remove(&object),
            };
        }
    }

    /// The role `object` has, as the plan leaves it.
    pub fn role(&self, object: (u32, u32)) -> Option<Role> {
        self.table.roles.get(&object).copied()
    }
}

/// Check one command against the image rules (stream version 19, module
/// docs) and apply its effect on the plan. `index` is where the command
/// lands in the planned commands; `bo_sibling` says whether an object is a
/// BO's sibling as the plan leaves it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_image(
    plan: &mut ImagePlan<'_>,
    device: &Device<'_>,
    context: u32,
    index: usize,
    command: &Command,
    textures: &Textures,
    renderbuffers: &Renderbuffers,
    bo_sibling: &dyn Fn((u32, u32)) -> bool,
) -> Result<(), i32> {
    if !matches!(command, Command::TextureKeep(_)) {
        plan.orphan = None;
    }
    match *command {
        Command::ImageCreate(c) => {
            plan.free_name(c.image)?;
            let object = match c.kind {
                img::TEXTURE => {
                    let max = check_face(textures, c.object, c.face, c.level)?;
                    if c.desc.type_ == 0 {
                        return Err(EINVAL);
                    }
                    check_desc(&c.desc, max)?;
                    (fb::TEXTURE, c.object)
                }
                img::RENDERBUFFER => {
                    if !renderbuffers.contains(&c.object) {
                        return Err(ENOENT);
                    }
                    if c.face != 0 || c.level != 0 || c.desc.type_ != 0 {
                        return Err(EINVAL);
                    }
                    check_desc(&c.desc, kgpu_stream::limits::MAX_RENDERBUFFER_SIZE)?;
                    (fb::RENDERBUFFER, c.object)
                }
                _ => return Err(EINVAL),
            };
            // A sibling is never a source (the guest driver answers
            // EGL_BAD_ACCESS); another image of a source is allowed.
            if bo_sibling(object) || matches!(plan.role(object), Some(Role::Sibling(_))) {
                return Err(EINVAL);
            }
            let key = plan.new_key(device)?;
            let migrated = c.kind == img::RENDERBUFFER && color_renderbuffer(c.desc.format);
            let image = GlImage {
                refs: 0, desc: c.desc, kind: c.kind, face: c.face, level: c.level, migrated, stored: true,
            };
            ImagePlan::push(&mut plan.created, (key, image))?;
            ImagePlan::push(&mut plan.refs, (key, 1))?;
            plan.table.to_mut().names.insert(c.image, key);
            // A color renderbuffer's storage moves into a texture, and the
            // renderbuffer becomes that texture's sibling.
            plan.set_role(object, Some(if migrated { Role::Sibling(key) } else { Role::Source(key) }));
            ImagePlan::push(&mut plan.resolved, (index, key))?;
        }
        Command::ImageRelease { image } => {
            let key = plan.named(image)?;
            plan.table.to_mut().names.remove(&image);
            ImagePlan::push(&mut plan.refs, (key, -1))?;
        }
        Command::ImageExport { image, to } => {
            let key = plan.named(image)?;
            if to == context {
                return Err(EINVAL);
            }
            // A receiving context that is lost or destroyed takes nothing,
            // so the export records no offer and succeeds. The driver learns
            // of the loss only at its next call, so its export may follow a
            // fault of the receiver's that is already in the ring; refusing
            // it would lose the innocent exporter (Task 12 review I2). With
            // no offer, a later context that reuses the id finds none.
            if !(device.live)(to) {
                return Ok(());
            }
            let outstanding = device.offers.iter().enumerate().filter(|(i, o)| o.from == context && !plan.taken.contains(i)).count()
                + plan.offers.len();
            if outstanding >= img::MAX_OFFERS {
                return Err(ENOSPC);
            }
            ImagePlan::push(&mut plan.offers, Offer { from: context, to, image, key })?;
            ImagePlan::push(&mut plan.refs, (key, 1))?;
        }
        Command::ImageImport { image, from, source, desc } => {
            plan.free_name(image)?;
            let max = if desc.type_ == 0 { kgpu_stream::limits::MAX_RENDERBUFFER_SIZE } else { tex::max_size(tex::TEXTURE_2D, 0).ok_or(EINVAL)? };
            check_desc(&desc, max)?;
            let offer = device
                .offers
                .iter()
                .enumerate()
                .find(|(i, o)| o.from == from && o.to == context && o.image == source && !plan.taken.contains(i));
            let key = match offer {
                Some((i, o)) => {
                    let found = plan.image(device, o.key).ok_or(EPROTO)?;
                    // The importer names what it was offered; anything else
                    // is a driver defect, refused rather than aliased.
                    if found.desc != desc {
                        return Err(EINVAL);
                    }
                    ImagePlan::push(&mut plan.taken, i)?;
                    ImagePlan::push(&mut plan.refs, (o.key, -1))?;
                    o.key
                }
                None => {
                    let key = plan.new_key(device)?;
                    let kind = if desc.type_ == 0 { img::RENDERBUFFER } else { img::TEXTURE };
                    let dead = GlImage {
                        refs: 0, desc, kind, face: tex::TEXTURE_2D, level: 0, migrated: false, stored: false,
                    };
                    ImagePlan::push(&mut plan.created, (key, dead))?;
                    key
                }
            };
            ImagePlan::push(&mut plan.refs, (key, 1))?;
            plan.table.to_mut().names.insert(image, key);
        }
        Command::TextureFromImage { texture, image } => {
            if texture_target(textures, texture)? != tex::TEXTURE_2D {
                return Err(EINVAL);
            }
            let key = plan.named(image)?;
            let found = plan.image(device, key).ok_or(EPROTO)?;
            if !found.texture_sibling_ok() {
                return Err(EINVAL);
            }
            if matches!(plan.role((fb::TEXTURE, texture)), Some(Role::Source(_))) {
                ImagePlan::push(&mut plan.sources, index)?;
            }
            plan.set_role((fb::TEXTURE, texture), Some(Role::Sibling(key)));
            ImagePlan::push(&mut plan.resolved, (index, key))?;
        }
        Command::RenderbufferFromImage { renderbuffer, image } => {
            if !renderbuffers.contains(&renderbuffer) {
                return Err(ENOENT);
            }
            let key = plan.named(image)?;
            let found = plan.image(device, key).ok_or(EPROTO)?;
            renderbuffer_format(&found.desc).ok_or(EINVAL)?;
            plan.set_role((fb::RENDERBUFFER, renderbuffer), Some(Role::Sibling(key)));
            ImagePlan::push(&mut plan.resolved, (index, key))?;
        }
        Command::TextureOrphan { texture } => {
            texture_target(textures, texture)?;
            if !matches!(plan.role((fb::TEXTURE, texture)), Some(Role::Source(_))) {
                return Err(EINVAL);
            }
            plan.set_role((fb::TEXTURE, texture), None);
            plan.orphan = Some(texture);
        }
        Command::TextureKeep(k) => {
            if plan.orphan != Some(k.texture) {
                return Err(EINVAL);
            }
            let max = check_face(textures, k.texture, k.face, k.level)?;
            if k.desc.type_ == 0 {
                return Err(EINVAL);
            }
            check_desc(&k.desc, max)?;
        }
        // Re-specifying a sibling orphans it (fresh storage); a source is
        // re-specified in place unless the driver orphaned it first, and a
        // renderbuffer, source or sibling, gets fresh storage. A destroyed
        // object has no role.
        Command::TextureImage(TextureImage { texture, .. })
        | Command::TexImage(kgpu_stream::TexImage { texture, .. })
        | Command::TexStorage(kgpu_stream::TexStorage { texture, .. })
        | Command::TextureCopy(kgpu_stream::TextureCopy { texture, .. }) => {
            if matches!(plan.role((fb::TEXTURE, texture)), Some(Role::Sibling(_))) {
                plan.set_role((fb::TEXTURE, texture), None);
            }
        }
        Command::TextureFromBo { texture, .. } => {
            if matches!(plan.role((fb::TEXTURE, texture)), Some(Role::Source(_))) {
                ImagePlan::push(&mut plan.sources, index)?;
            }
            plan.set_role((fb::TEXTURE, texture), None);
        }
        Command::TextureDestroy { texture } => {
            plan.set_role((fb::TEXTURE, texture), None);
        }
        Command::RenderbufferStorage { renderbuffer, .. }
        | Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample { renderbuffer, .. })
        | Command::RenderbufferFromBo { renderbuffer, .. }
        | Command::RenderbufferDestroy { renderbuffer } => {
            plan.set_role((fb::RENDERBUFFER, renderbuffer), None);
        }
        // A sibling's levels past 0 would live in the image's shared
        // texture: the guest driver refuses it, as for a BO's sibling.
        Command::GenerateMipmap { texture } => {
            if matches!(plan.role((fb::TEXTURE, texture)), Some(Role::Sibling(_))) {
                return Err(EINVAL);
            }
        }
        _ => {}
    }
    Ok(())
}
