//! Files the next message attaches: from `/attach` and the file picker,
//! the camera, drag and drop, or paste. Each file's content is sniffed in
//! the page as the daemon sniffs it, checked against what the selected
//! model accepts, and uploaded at once in chunks (the shared upload
//! policy); the draft shows it as a chip. Media the model does not take
//! goes up with its own type, and a request whose model does not take it
//! sends its label; unrecognized content goes up as a `file` upload. A new
//! session's draft keeps its
//! files in the page until the first message created the session, then
//! uploads them. An image too large is offered downscaled through a
//! canvas; video never is.

use cookie_agent_client_state::uploads::{
    AcceptedMedia, UploadFailure, UploadWatch, attached_as_file, attached_by_name, upload,
};
use cookie_agent_protocol::{ArtifactRef, SessionId, UploadKind, media_sniff::validate_upload};
use cookie_agent_protocol_transport::Client;
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;
use crate::attach::{
    Assessment, ImageLimits, assess, downscale_target, image_limits, shrink_again, tightened,
};

/// How many smaller sizes a downscale tries before it gives up.
const DOWNSCALE_TRIES: usize = 6;

thread_local! {
    /// The `Blob` URL of each draft picture's bytes, by the digest its chip
    /// names, for the chip's thumbnail; revoked once no draft attaches it.
    static THUMBNAILS: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The thumbnail URL of the draft's picture `sha256`, while it has one.
pub fn draft_thumbnail(sha256: &str) -> Option<String> {
    THUMBNAILS.with(|thumbnails| thumbnails.borrow().get(sha256).cloned())
}

/// Keeps a thumbnail URL of `bytes` for the chip of `sha256` when they are
/// a picture.
fn keep_thumbnail(sha256: &str, bytes: &[u8]) {
    let Some(media_type) = validate_upload(bytes)
        .ok()
        .filter(|upload| upload.kind == "image")
        .map(|upload| upload.media_type)
    else {
        return;
    };
    let array = js_sys::Uint8Array::from(bytes);
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(media_type);
    let Ok(blob) = web_sys::Blob::new_with_u8_array_sequence_and_options(
        &js_sys::Array::of1(&array),
        &options,
    ) else {
        return;
    };
    let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob) else {
        return;
    };
    if let Some(before) =
        THUMBNAILS.with(|thumbnails| thumbnails.borrow_mut().insert(sha256.to_owned(), url))
    {
        let _ = web_sys::Url::revoke_object_url(&before);
    }
}

/// A file a new session's draft attaches: a chip at once, under a stand-in
/// reference, and uploaded once the first message created the session.
#[derive(Clone)]
pub(super) struct DraftFile {
    artifact: ArtifactRef,
    name: String,
    bytes: Vec<u8>,
    kind: UploadKind,
}

/// A file the page reads before it attaches it: its chip's ID, the draft
/// it goes to (`None` for a new session's), and its name.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadingFile {
    pub id: u64,
    pub slot: Option<SessionId>,
    pub name: String,
}

/// A file going up for a session's draft, or with a new session's first
/// message: a chip showing how much of it is sent, whose × cancels it.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingUpload {
    pub id: u64,
    pub session_id: SessionId,
    pub name: String,
    pub byte_length: u64,
    pub sent: u64,
}

impl PendingUpload {
    /// How much of it is sent, in whole percent.
    pub fn percent(&self) -> u64 {
        (self.sent.saturating_mul(100) / self.byte_length.max(1)).min(100)
    }
}

/// What an upload tells its chip; taking the chip away cancels it.
struct ChipWatch {
    workspace: Workspace,
    id: u64,
}

impl UploadWatch for ChipWatch {
    fn sent(&self, bytes: u64) {
        self.workspace.uploads.update(|uploads| {
            if let Some(upload) = uploads.iter_mut().find(|upload| upload.id == self.id) {
                upload.sent = bytes;
            }
        });
    }

    fn cancelled(&self) -> bool {
        !self
            .workspace
            .uploads
            .with_untracked(|uploads| uploads.iter().any(|upload| upload.id == self.id))
    }
}

/// How many times an upload goes up when the connections it goes over
/// drop: a phone's file picker can leave the page on a connection that is
/// already gone but not yet noticed.
const UPLOAD_TRIES: u32 = 3;

/// A file the page cannot attach as it is, and what it offers instead.
#[derive(Clone, Debug, PartialEq)]
pub struct AttachOffer {
    pub name: String,
    /// Why it cannot be attached as it is.
    pub reason: String,
    /// The image limits a downscale must meet, or `None` for a file that
    /// starts like media but does not parse, offered as a file the model
    /// sees by its label (`docs/site/specs/attachment-handling.md` 3.2).
    pub limits: Option<ImageLimits>,
    /// How a downscale offer declined attaches the file as it is.
    pub as_is: UploadKind,
}

impl Workspace {
    /// What the model of the next message accepts: the draft's model, as
    /// the runtime snapshot describes it.
    pub fn accepted_media(self) -> Option<AcceptedMedia> {
        let draft = self.draft.get()?;
        // An ACP agent takes what it advertised when it last started on the
        // runtime it runs on.
        if let Some(agent) = self.draft_acp_agent() {
            return Some(AcceptedMedia {
                model: agent.id.to_string(),
                media: cookie_agent_client_state::acp::input_media(
                    &agent,
                    &self.agent_runtimes(),
                    self.agent_host().as_ref(),
                ),
            });
        }
        self.with_runtime(|runtime| {
            let media = runtime
                .snapshot()?
                .models
                .iter()
                .find(|model| model.key == draft.model.model)?
                .input_media
                .clone();
            Some(AcceptedMedia {
                model: runtime.model_names().short_label(&draft.model.model),
                media,
            })
        })
    }

    // Keep the draft waiting for a local read or image decode, just as
    // for an upload: a quick send cannot leave the file out.
    fn start_read(self, name: &str) -> ReadingFile {
        self.next_upload.update_value(|next| *next += 1);
        let file = ReadingFile {
            id: self.next_upload.get_value(),
            slot: (!self.new_session.get_untracked())
                .then(|| self.selected.get_untracked())
                .flatten(),
            name: name.to_owned(),
        };
        self.reading.update(|reading| reading.push(file.clone()));
        file
    }

    fn finish_read(self, file: &ReadingFile) -> bool {
        self.reading
            .update(|reading| reading.retain(|item| item.id != file.id));
        let slot = file.slot.map_or(
            super::ComposerSlot::NewSession,
            super::ComposerSlot::Session,
        );
        if self.composer_slot() != Some(slot) {
            self.status
                .set(format!("Session changed; {} was not attached.", file.name));
            return false;
        }
        true
    }

    /// Reads and attaches each of `files`.
    pub fn attach_files(self, files: Vec<web_sys::File>) {
        for file in files {
            let name = upload_name(&file.name());
            let reading = self.start_read(&name);
            spawn_local(async move {
                let read = crate::files::read_file(&file).await;
                if !self.finish_read(&reading) {
                    return;
                }
                match read {
                    Ok(bytes) => self.attach_bytes(name, bytes),
                    Err(error) => self.status.set(format!("could not read {name}: {error}")),
                }
            });
        }
    }

    /// The files the page still reads for the draft the composer shows.
    pub fn draft_reading(self) -> Vec<ReadingFile> {
        let slot = (!self.new_session.get())
            .then(|| self.selected.get())
            .flatten();
        self.reading.with(|reading| {
            reading
                .iter()
                .filter(|file| file.slot == slot)
                .cloned()
                .collect()
        })
    }

    /// Attaches `bytes` as `name`: uploads them when they fit, offers a
    /// downscale for an image that does not, and says why otherwise.
    pub fn attach_bytes(self, name: String, bytes: Vec<u8>) {
        if !self.writable() {
            self.status
                .set("cannot attach files in a read-only session".into());
            return;
        }
        let Some(accepted) = self.accepted_media_untracked() else {
            self.status
                .set("select a model before attaching a file".into());
            return;
        };
        match assess(&name, &bytes, &accepted) {
            Assessment::Attach => self.upload(name, bytes, UploadKind::Media, None),
            Assessment::Downscale {
                reason,
                limits,
                as_is,
            } => self.offer_downscale(name, reason, limits, as_is, bytes),
            Assessment::AsMedia(reason) => {
                let note = attached_by_name(&name, &reason);
                self.upload(name, bytes, UploadKind::Media, Some(note));
            }
            Assessment::AsFile(reason) => {
                let note = attached_as_file(&name, &reason);
                self.upload(name, bytes, UploadKind::File, Some(note));
            }
            Assessment::OfferAsFile(reason) => self.offer_as_file(name, reason, bytes),
            Assessment::Refuse(reason) => self.status.set(reason),
        }
    }

    fn accepted_media_untracked(self) -> Option<AcceptedMedia> {
        leptos::prelude::untrack(|| self.accepted_media())
    }

    fn offer_downscale(
        self,
        name: String,
        reason: String,
        limits: ImageLimits,
        as_is: UploadKind,
        bytes: Vec<u8>,
    ) {
        self.offer_bytes.set_value(bytes);
        self.attach_offer.set(Some(AttachOffer {
            name,
            reason,
            limits: Some(limits),
            as_is,
        }));
    }

    /// Offers `name`, which could not be read as the media it starts like,
    /// as a file instead.
    fn offer_as_file(self, name: String, reason: String, bytes: Vec<u8>) {
        self.offer_bytes.set_value(bytes);
        self.attach_offer.set(Some(AttachOffer {
            name,
            reason,
            limits: None,
            as_is: UploadKind::File,
        }));
    }

    /// Accepts the offer to attach an unreadable file as a file.
    pub fn accept_as_file(self) {
        let Some(offer) = self.attach_offer.get_untracked() else {
            return;
        };
        let bytes = self
            .offer_bytes
            .try_update_value(std::mem::take)
            .unwrap_or_default();
        self.attach_offer.set(None);
        let note = attached_as_file(&offer.name, &offer.reason);
        self.upload(offer.name, bytes, UploadKind::File, Some(note));
    }

    /// Declines the offer: a downscale declined attaches the image as it
    /// is, which the model sees by its label; an unreadable file is
    /// dropped.
    pub fn dismiss_offer(self) {
        let offer = self.attach_offer.get_untracked();
        self.attach_offer.set(None);
        let bytes = self
            .offer_bytes
            .try_update_value(std::mem::take)
            .unwrap_or_default();
        if let Some(offer) = offer.filter(|offer| offer.limits.is_some())
            && !bytes.is_empty()
        {
            let note = match offer.as_is {
                UploadKind::Media => attached_by_name(&offer.name, &offer.reason),
                UploadKind::File => attached_as_file(&offer.name, &offer.reason),
            };
            self.upload(offer.name, bytes, offer.as_is, Some(note));
        }
    }

    /// Accepts the downscale offer: re-encodes the image smaller until it
    /// fits, then attaches it.
    pub fn accept_downscale(self) {
        let Some(offer) = self.attach_offer.get_untracked() else {
            return;
        };
        let Some(limits) = offer.limits else {
            return;
        };
        let bytes = self
            .offer_bytes
            .try_update_value(std::mem::take)
            .unwrap_or_default();
        self.attach_offer.set(None);
        let Some(accepted) = self.accepted_media_untracked() else {
            return;
        };
        let media_type = validate_upload(&bytes)
            .map(|upload| upload.media_type)
            .unwrap_or("image/png");
        // JPEG where the model takes it: it shrinks photos the most.
        let jpeg = accepted
            .check(&offer.name, "image", "image/jpeg", 0, None)
            .is_ok();
        let (encoding, extension) = if jpeg {
            ("image/jpeg", "jpg")
        } else {
            ("image/png", "png")
        };
        let name = renamed(&offer.name, extension);
        self.status.set(format!("downscaling {}…", offer.name));
        let reading = self.start_read(&offer.name);
        spawn_local(async move {
            let decoded = crate::files::decode_image(&bytes, media_type).await;
            if !self.finish_read(&reading) {
                return;
            }
            let image = match decoded {
                Ok(image) => image,
                Err(error) => {
                    self.status.set(format!(
                        "could not read {} as an image: {error}",
                        offer.name
                    ));
                    return;
                }
            };
            let (width, height) = (image.natural_width(), image.natural_height());
            let mut size = downscale_target(width, height, bytes.len() as u64, limits)
                .unwrap_or_else(|| shrink_again(width, height));
            for _ in 0..DOWNSCALE_TRIES {
                let encoded = match crate::files::encode_image(&image, size, encoding) {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        self.status.set(format!("could not downscale: {error}"));
                        return;
                    }
                };
                let fits = encoded.len() as u64 <= limits.max_bytes;
                match assess(&name, &encoded, &accepted) {
                    Assessment::Attach if fits => {
                        self.status.set(format!(
                            "downscaled {} to {}×{}",
                            offer.name, size.0, size.1
                        ));
                        self.upload(name, encoded, UploadKind::Media, None);
                        return;
                    }
                    Assessment::Refuse(reason)
                    | Assessment::AsMedia(reason)
                    | Assessment::AsFile(reason)
                    | Assessment::OfferAsFile(reason) => {
                        self.status.set(reason);
                        return;
                    }
                    Assessment::Attach | Assessment::Downscale { .. } => {
                        size = shrink_again(size.0, size.1);
                    }
                }
            }
            self.status
                .set(format!("{} could not be made small enough", offer.name));
        });
    }

    /// Uploads `bytes` into the viewed session's store and adds the file
    /// to the draft; a new session's draft keeps them until its first
    /// message.
    fn upload(self, name: String, bytes: Vec<u8>, kind: UploadKind, note: Option<String>) {
        if self.new_session.get_untracked() {
            self.hold_draft_file(name, bytes, kind);
            return;
        }
        let Some(session_id) = self.selected.get_untracked() else {
            return;
        };
        // Its chip shows at once, connected or not: a phone's file picker
        // sends the page to the background, which often drops its
        // connection, and the file comes back while the page reconnects.
        let watch = self.begin_upload(session_id, &name, bytes.len());
        spawn_local(async move {
            let uploaded = self
                .upload_when_connected(session_id, &name, &bytes, kind, &watch)
                .await;
            if !self.end_upload(watch.id) {
                return;
            }
            match uploaded {
                // It joins its session's draft, shown or put aside.
                Ok(artifact) => {
                    keep_thumbnail(&artifact.sha256, &bytes);
                    self.status.set(note.unwrap_or_else(|| {
                        format!(
                            "attached {}",
                            cookie_agent_client_state::attachment_chip(&artifact)
                        )
                    }));
                    self.attach_to_draft(session_id, artifact);
                }
                Err(failure) => self.refuse_upload(name, bytes, failure),
            }
        });
    }

    /// Uploads `bytes` as `name` over the page's connection, waiting for
    /// one while the page reconnects, and going up again on the next
    /// connection when the one it used dropped mid-way, up to
    /// [`UPLOAD_TRIES`] times. Waiting ends when the user cancels its chip.
    async fn upload_when_connected(
        self,
        session_id: SessionId,
        name: &str,
        bytes: &[u8],
        kind: UploadKind,
        watch: &ChipWatch,
    ) -> Result<ArtifactRef, UploadFailure> {
        let mut used = None;
        let mut tries = 0;
        loop {
            let Some((client, connection)) = self.connected_after(used, watch).await else {
                return Err(UploadFailure {
                    message: format!("cancelled the upload of {name}"),
                    too_large: None,
                    cancelled: true,
                    disconnected: false,
                });
            };
            tries += 1;
            match upload(
                &client,
                session_id,
                name,
                Some(name.to_owned()),
                bytes,
                kind,
                watch,
            )
            .await
            {
                Err(failure) if failure.disconnected && tries < UPLOAD_TRIES => {
                    used = Some(connection);
                }
                result => return result,
            }
        }
    }

    /// The page's connection and its number once it has one newer than
    /// `used` (any, for `None`), waiting while the page reconnects; `None`
    /// once `watch`'s chip is cancelled.
    async fn connected_after(self, used: Option<u64>, watch: &ChipWatch) -> Option<(Client, u64)> {
        loop {
            if watch.cancelled() {
                return None;
            }
            let connection = self.connection.get_value();
            if used.is_none_or(|used| connection > used)
                && let Some(client) = self.client()
            {
                return Some((client, connection));
            }
            gloo_timers::future::TimeoutFuture::new(250).await;
        }
    }

    /// Shows a chip for `name`, `byte_length` bytes going up for
    /// `session_id`, and returns what its upload tells it.
    fn begin_upload(self, session_id: SessionId, name: &str, byte_length: usize) -> ChipWatch {
        self.next_upload.update_value(|next| *next += 1);
        let id = self.next_upload.get_value();
        self.uploads.update(|uploads| {
            uploads.push(PendingUpload {
                id,
                session_id,
                name: name.to_owned(),
                byte_length: byte_length as u64,
                sent: 0,
            });
        });
        ChipWatch {
            workspace: self,
            id,
        }
    }

    /// Takes upload `id`'s chip away once it ended; `false` when its ×
    /// already cancelled it.
    fn end_upload(self, id: u64) -> bool {
        let mut shown = false;
        self.uploads.update(|uploads| {
            let before = uploads.len();
            uploads.retain(|upload| upload.id != id);
            shown = uploads.len() != before;
        });
        shown
    }

    /// Cancels upload `id`: its chip goes, and the upload stops before its
    /// next chunk.
    pub fn cancel_upload(self, id: u64) {
        if let Some(name) = self.uploads.with_untracked(|uploads| {
            uploads
                .iter()
                .find(|upload| upload.id == id)
                .map(|upload| upload.name.clone())
        }) {
            self.end_upload(id);
            self.status.set(format!("cancelled the upload of {name}"));
        }
    }

    /// How many files are still going up for `session_id`: its message is
    /// not sent until they joined its draft.
    pub fn uploads_for(self, session_id: Option<SessionId>) -> usize {
        self.uploads.with(|uploads| {
            uploads
                .iter()
                .filter(|upload| Some(upload.session_id) == session_id)
                .count()
        })
    }

    /// The files going up for the draft the composer shows.
    pub fn draft_uploads(self) -> usize {
        let reading = self.draft_reading().len();
        if self.new_session.get() {
            return reading;
        }
        self.uploads_for(self.selected.get()) + reading
    }

    fn add_attachment(self, artifact: ArtifactRef) {
        self.attachments.update(|attachments| {
            if !attachments
                .iter()
                .any(|attached| attached.sha256 == artifact.sha256)
            {
                attachments.push(artifact);
            }
        });
    }

    /// Says why `name` was not uploaded, offering a smaller copy of an
    /// image the daemon found too large.
    fn refuse_upload(self, name: String, bytes: Vec<u8>, failure: UploadFailure) {
        let image = validate_upload(&bytes).is_ok_and(|upload| upload.kind == "image");
        let limits = self
            .accepted_media_untracked()
            .as_ref()
            .and_then(image_limits);
        match (failure.too_large, limits) {
            (Some(refused), Some(limits)) if image => {
                // Refused as it is, it can still go up as a file.
                self.offer_downscale(
                    name,
                    failure.message,
                    tightened(limits, refused),
                    UploadKind::File,
                    bytes,
                );
            }
            _ => self.status.set(failure.message),
        }
    }

    /// Keeps a new session's file in the page, as a chip under a stand-in
    /// reference, until the first message created the session.
    fn hold_draft_file(self, name: String, bytes: Vec<u8>, kind: UploadKind) {
        self.next_draft_file.update_value(|next| *next += 1);
        let media_type = match kind {
            UploadKind::File => cookie_agent_protocol::FILE_UPLOAD_MEDIA_TYPE.to_owned(),
            UploadKind::Media => validate_upload(&bytes).map_or_else(
                |_| cookie_agent_protocol::FILE_UPLOAD_MEDIA_TYPE.to_owned(),
                |upload| upload.media_type.to_owned(),
            ),
        };
        let artifact = ArtifactRef {
            sha256: format!("{:064x}", self.next_draft_file.get_value()),
            byte_length: bytes.len() as u64,
            media_type,
            filename: Some(name.clone()),
            folder: None,
        };
        self.status.set(format!(
            "attached {}; it is uploaded with the first message",
            cookie_agent_client_state::attachment_chip(&artifact)
        ));
        keep_thumbnail(&artifact.sha256, &bytes);
        self.add_attachment(artifact.clone());
        self.draft_files.update_value(|held| {
            held.push(DraftFile {
                artifact,
                name,
                bytes,
                kind,
            });
        });
    }

    /// Whether `files` holds a file of the new session's draft.
    pub(super) fn holds_draft_files(self, files: &[ArtifactRef]) -> bool {
        self.draft_files.with_value(|held| {
            files
                .iter()
                .any(|file| held.iter().any(|draft| draft.artifact == *file))
        })
    }

    /// Uploads the draft's files among `files` into `session_id`, which the
    /// first message just created, each with its chip in that session's
    /// composer: `files` with each one's own reference, less those whose
    /// upload was cancelled, or, when one was not uploaded (which the status
    /// line says), the ones that were.
    pub(super) async fn upload_draft_files(
        self,
        client: &Client,
        session_id: SessionId,
        files: Vec<ArtifactRef>,
    ) -> Result<Vec<ArtifactRef>, Vec<ArtifactRef>> {
        let held = self.draft_files.with_value(Clone::clone);
        let mut uploaded = Vec::new();
        let mut refused = false;
        for file in files {
            let Some(draft) = held.iter().find(|draft| draft.artifact == file) else {
                uploaded.push(file);
                continue;
            };
            let watch = self.begin_upload(session_id, &draft.name, draft.bytes.len());
            let result = upload(
                client,
                session_id,
                &draft.name,
                Some(draft.name.clone()),
                &draft.bytes,
                draft.kind,
                &watch,
            )
            .await;
            if !self.end_upload(watch.id) {
                continue;
            }
            match result {
                Ok(artifact) => uploaded.push(artifact),
                Err(failure) if failure.cancelled => {}
                Err(failure) => {
                    refused = true;
                    self.refuse_upload(draft.name.clone(), draft.bytes.clone(), failure);
                }
            }
        }
        self.draft_files.set_value(Vec::new());
        if refused { Err(uploaded) } else { Ok(uploaded) }
    }

    /// Revokes the chip thumbnails of files no draft attaches any more:
    /// neither the composer's, `attached`, nor one put aside.
    pub fn prune_draft_thumbnails(self, attached: &[ArtifactRef]) {
        let gone = THUMBNAILS.with(|thumbnails| {
            let mut thumbnails = thumbnails.borrow_mut();
            let gone = thumbnails
                .keys()
                .filter(|sha256| {
                    !attached.iter().any(|file| file.sha256 == **sha256)
                        && !self.parked_draft_attaches(sha256)
                })
                .cloned()
                .collect::<Vec<_>>();
            gone.into_iter()
                .filter_map(|sha256| thumbnails.remove(&sha256))
                .collect::<Vec<_>>()
        });
        for url in gone {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
    }

    /// Asks the daemon what the next message would give its model of each
    /// draft file whenever the files, the draft's model or agent, or the
    /// session's runtimes change, a moment after the last change
    /// (`docs/site/specs/attachment-handling.md` section 10). A new
    /// session's draft has no session to ask about: its chips judge from
    /// the model's accepted media alone.
    pub fn follow_deliveries(self) {
        Effect::new(move || {
            let files = self.attachments.get();
            let selection = self.draft.get();
            let _runtimes = self.agent_runtimes();
            let session = self.selected.get().filter(|_| !self.new_session.get());
            let request = self.delivery_request.get_value() + 1;
            self.delivery_request.set_value(request);
            let (Some(session_id), Some(selection), true) =
                (session, selection, self.answers_delivery.get())
            else {
                self.deliveries.set(std::collections::HashMap::new());
                return;
            };
            if files.is_empty() || self.holds_draft_files(&files) {
                self.deliveries.set(std::collections::HashMap::new());
                return;
            }
            let Some(client) = untrack(|| self.client()) else {
                return;
            };
            spawn_local(async move {
                gloo_timers::future::sleep(std::time::Duration::from_millis(150)).await;
                if self.delivery_request.get_value() != request {
                    return;
                }
                let answer = client
                    .attachment_delivery(cookie_agent_protocol::AttachmentDeliveryParams {
                        session: session_id,
                        files,
                        selection,
                    })
                    .await;
                if self.delivery_request.get_value() != request {
                    return;
                }
                // Without an answer the chips judge for themselves.
                self.deliveries.set(
                    answer
                        .map(|answer| {
                            answer
                                .files
                                .into_iter()
                                .map(|file| (file.sha256.clone(), file))
                                .collect()
                        })
                        .unwrap_or_default(),
                );
            });
        });
    }

    /// Takes the file `sha256` off the draft.
    pub fn remove_attachment(self, sha256: &str) {
        self.attachments
            .update(|attachments| attachments.retain(|artifact| artifact.sha256 != sha256));
        self.draft_files
            .update_value(|held| held.retain(|draft| draft.artifact.sha256 != sha256));
    }
}

/// What the composer says while `uploads` files still go up for its draft.
pub fn waiting_for_uploads(uploads: usize) -> String {
    match uploads {
        1 => "waiting for 1 upload".into(),
        uploads => format!("waiting for {uploads} uploads"),
    }
}

/// The name a file is attached under: its name without a directory, cut to
/// what an upload takes; `file` when it has none.
fn upload_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    if name.is_empty() {
        return "file".into();
    }
    let mut end = name.len().min(ArtifactRef::MAX_FILENAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

/// `name` with its extension replaced by `extension`.
fn renamed(name: &str, extension: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    upload_name(&format!("{stem}.{extension}"))
}

#[cfg(test)]
mod tests {
    use super::{renamed, upload_name};

    #[test]
    fn attached_names_drop_directories_and_downscales_take_their_encoding() {
        assert_eq!(upload_name("C:\\photos\\cat.png"), "cat.png");
        assert_eq!(upload_name("  "), "file");
        assert_eq!(upload_name(&"é".repeat(200)).len(), 254);
        assert_eq!(renamed("cat.photo.png", "jpg"), "cat.photo.jpg");
        assert_eq!(renamed("scan", "png"), "scan.png");
    }
}
