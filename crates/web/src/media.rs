//! Media in the page: a stored file's picture, player, or download link
//! drawn into an element (`show`), and the media viewer's state.

/// Draws the file at `url`, of `media_type`, into `element`: a picture or
/// video that opens in the media viewer, a player, or a download link.
pub(crate) fn show(element: &web_sys::Element, url: &str, media_type: &str, alt: &str) {
    let Some(document) = element.owner_document() else {
        return;
    };
    let viewable = media_type.starts_with("image/") || media_type.starts_with("video/");
    let (tag, attributes): (&str, &[(&str, &str)]) = if media_type.starts_with("image/") {
        (
            "img",
            &[
                ("alt", alt),
                ("draggable", "false"),
                ("class", "max-h-96 max-w-full rounded"),
            ],
        )
    } else if media_type.starts_with("video/") {
        // A still of its first frame; the viewer plays it.
        (
            "video",
            &[
                ("preload", "metadata"),
                ("muted", ""),
                ("playsinline", ""),
                ("class", "max-h-96 max-w-full rounded"),
            ],
        )
    } else if media_type.starts_with("audio/") {
        ("audio", &[("controls", "")])
    } else {
        ("a", &[("download", ""), ("class", "text-accent underline")])
    };
    let Ok(shown) = document.create_element(tag) else {
        return;
    };
    let source = if tag == "a" { "href" } else { "src" };
    let _ = shown.set_attribute(source, url);
    for (name, value) in attributes {
        let _ = shown.set_attribute(name, value);
    }
    if tag == "a" {
        shown.set_text_content(Some(if alt.is_empty() { "download" } else { alt }));
    }
    element.set_inner_html("");
    let shown = if viewable {
        opener(&document, shown, url, media_type, alt).unwrap_or_else(|shown| shown)
    } else {
        shown
    };
    let _ = element.append_child(&shown);
    let _ = element.set_attribute("data-shown", "yes");
}

/// `shown` inside a button that opens it in the media viewer (the
/// transcript's `open-media` action); `shown` back when there is no button.
fn opener(
    document: &web_sys::Document,
    shown: web_sys::Element,
    url: &str,
    media_type: &str,
    alt: &str,
) -> Result<web_sys::Element, web_sys::Element> {
    let Ok(button) = document.create_element("button") else {
        return Err(shown);
    };
    let video = media_type.starts_with("video/");
    let name = if !alt.is_empty() {
        alt
    } else if video {
        "video"
    } else {
        "image"
    };
    for (attribute, value) in [
        ("type", "button"),
        ("data-action", "open-media"),
        ("data-src", url),
        ("data-media-type", media_type),
        ("data-alt", alt),
        ("aria-label", &format!("Open {name}")),
        ("title", "Open in the viewer"),
        (
            "class",
            "media-open group relative block max-w-full cursor-zoom-in rounded hover:ring-2 hover:ring-accent focus-visible:ring-2 focus-visible:ring-accent",
        ),
    ] {
        let _ = button.set_attribute(attribute, value);
    }
    let _ = button.append_child(&shown);
    if video {
        let _ = button.insert_adjacent_html(
            "beforeend",
            &format!(
                "<span class=\"pointer-events-none absolute inset-0 flex items-center justify-center\">{}</span>",
                crate::icons::svg(
                    icondata::LuCirclePlay,
                    "text-5xl text-white/90 drop-shadow group-hover:text-white",
                )
            ),
        );
    }
    Ok(button)
}

/// A media file open in the media viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewing {
    /// The file's `Blob` URL; empty until an asset opened from the Assets
    /// tab is read (`docs/site/specs/asset-opening.md` section 4).
    pub url: String,
    /// Where it downloads from when that is not `url`: its HTTP URL that
    /// answers as an attachment, under the file's own name.
    pub download: Option<String>,
    pub media_type: String,
    /// The file's label; empty when it has none.
    pub alt: String,
    /// The asset it is, when it is one: its handle, and its store and ID.
    pub handle: Option<String>,
    pub asset: Option<(
        cookie_agent_protocol::AssetStore,
        cookie_agent_protocol::AssetId,
    )>,
    /// The session's stored file it is, read when `url` is empty: its
    /// digest and name.
    pub stored: Option<(String, String)>,
    /// The call that returned it to the agent, when it opened from a work
    /// row's strip (`docs/site/specs/folded-media.md` section 4.1).
    pub call: Option<SeenCall>,
}

/// The call a file of a work row's strip came from, which the viewer's
/// caption names and its *Show call* opens the fold at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenCall {
    /// The call's header, as its row shows it.
    pub header: String,
    pub call_id: String,
    /// The work row's block key.
    pub block_key: String,
    /// Why the model never saw the file, when it did not.
    pub not_shown: Option<String>,
}

impl Viewing {
    /// The file is a video (else an image).
    pub fn is_video(&self) -> bool {
        self.media_type.starts_with("video/")
    }

    /// What the viewer calls the file.
    pub fn title(&self) -> &str {
        if self.alt.is_empty() {
            &self.media_type
        } else {
            &self.alt
        }
    }
}

/// The smallest and largest zoom of the media viewer, against the file
/// fitted to the window.
pub const MIN_ZOOM: f64 = 0.25;
pub const MAX_ZOOM: f64 = 32.0;

/// How the media viewer shows its file: zoomed by `scale` about the
/// file's centre, then moved by `x` and `y` pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub scale: f64,
    pub x: f64,
    pub y: f64,
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            scale: 1.0,
            x: 0.0,
            y: 0.0,
        }
    }
}

impl Zoom {
    /// Zoomed by `factor`, keeping the point at `x`, `y` (pixels from the
    /// stage's centre, where the fitted file's centre sits) where it is.
    pub fn zoom_at(self, factor: f64, x: f64, y: f64) -> Self {
        let scale = (self.scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = scale / self.scale;
        Self {
            scale,
            x: x - (x - self.x) * ratio,
            y: y - (y - self.y) * ratio,
        }
    }

    /// Moved by `dx`, `dy` pixels.
    pub fn panned(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    /// The CSS `transform` showing it.
    pub fn transform(self) -> String {
        format!(
            "translate({:.1}px, {:.1}px) scale({:.4})",
            self.x, self.y, self.scale
        )
    }

    /// The zoom as a percentage, "250%".
    pub fn percent(self) -> String {
        format!("{:.0}%", self.scale * 100.0)
    }
}

/// Where a one-finger drag across a file at its fitted size takes the
/// viewer when it ends: `1` to the next file, `-1` to the one before, `0`
/// back where it was. It turns when the drag went sideways more than up or
/// down, and far (a fifth of the stage, `width`) or fast (a flick of half a
/// pixel a millisecond over at least 24 px, in `millis`); a drag to the
/// left brings the next file, as a page turns.
#[must_use]
pub fn swipe_turn(dx: f64, dy: f64, width: f64, millis: f64) -> i8 {
    let across = dx.abs();
    if across <= dy.abs() {
        return 0;
    }
    let far = width > 0.0 && across >= width / 5.0;
    let fast = millis > 0.0 && across >= 24.0 && across / millis >= 0.5;
    match (far || fast, dx < 0.0) {
        (false, _) => 0,
        (true, true) => 1,
        (true, false) => -1,
    }
}

/// A video's position as `m:ss.ss`, or `h:mm:ss.ss` past an hour; `0:00.00`
/// for a position not known yet.
pub fn clock(seconds: f64) -> String {
    let seconds = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    let hundredths = (seconds * 100.0).floor() as u64;
    let (whole, hundredths) = (hundredths / 100, hundredths % 100);
    let (hours, minutes, seconds) = (whole / 3600, whole / 60 % 60, whole % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{hundredths:02}")
    } else {
        format!("{minutes}:{seconds:02}.{hundredths:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swipe_turns_when_it_goes_far_or_fast_and_sideways() {
        // Far enough, slowly: a fifth of a 400 px stage.
        assert_eq!(swipe_turn(-80.0, 10.0, 400.0, 900.0), 1);
        assert_eq!(swipe_turn(80.0, 10.0, 400.0, 900.0), -1);
        assert_eq!(swipe_turn(-79.0, 10.0, 400.0, 900.0), 0);
        // A flick: short but fast, though not a twitch.
        assert_eq!(swipe_turn(-30.0, 0.0, 400.0, 50.0), 1);
        assert_eq!(swipe_turn(-20.0, 0.0, 400.0, 10.0), 0);
        // Up or down more than sideways turns nothing.
        assert_eq!(swipe_turn(-150.0, 160.0, 400.0, 100.0), 0);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        let zoom = Zoom::default().zoom_at(2.0, 100.0, -50.0);
        assert_eq!(zoom.scale, 2.0);
        // The file point under (100, -50) was (100, -50) and is again.
        assert_eq!(
            (zoom.x + 100.0 * zoom.scale, zoom.y - 50.0 * zoom.scale),
            (100.0, -50.0)
        );
        let back = zoom.zoom_at(0.5, 100.0, -50.0);
        assert_eq!(back, Zoom::default());
    }

    #[test]
    fn zoom_stays_within_its_bounds() {
        let zoom = Zoom::default();
        assert_eq!(zoom.zoom_at(1000.0, 0.0, 0.0).scale, MAX_ZOOM);
        assert_eq!(zoom.zoom_at(0.001, 0.0, 0.0).scale, MIN_ZOOM);
        // At a bound, zooming further moves nothing.
        let most = Zoom {
            scale: MAX_ZOOM,
            x: 10.0,
            y: 20.0,
        };
        assert_eq!(most.zoom_at(2.0, 300.0, 300.0), most);
    }

    #[test]
    fn panning_moves_the_file() {
        let zoom = Zoom {
            scale: 3.0,
            x: 1.0,
            y: 2.0,
        }
        .panned(-4.0, 5.0);
        assert_eq!(
            zoom,
            Zoom {
                scale: 3.0,
                x: -3.0,
                y: 7.0
            }
        );
        assert_eq!(zoom.transform(), "translate(-3.0px, 7.0px) scale(3.0000)");
        assert_eq!(zoom.percent(), "300%");
    }

    #[test]
    fn clock_shows_hundredths_and_hours_only_past_one() {
        assert_eq!(clock(0.0), "0:00.00");
        assert_eq!(clock(f64::NAN), "0:00.00");
        assert_eq!(clock(65.257), "1:05.25");
        assert_eq!(clock(3_725.5), "1:02:05.50");
    }
}
