//! The daemon's address (`docs/site/specs/onboarding-address.md`): the
//! question onboarding's last step and the form where a link is made ask,
//! its answers, what each saves, and what a check found. One copy of the
//! words and rules for every client.

use cookie_agent_protocol::{
    AddressCheckOutcome, AddressCheckParams, AddressCheckResult, ConfigApplyParams, ConfigChange,
    ConfigGetResult,
};
use cookie_agent_protocol_transport::Client;

use crate::config::ConfigApplyOutcome;

/// Where the public port listens when `[public] listen` is not set.
pub const PUBLIC_LISTEN: &str = "127.0.0.1:7420";

/// The daemon's port when `[server] port` is not set.
const DAEMON_PORT: u16 = 7419;

pub const QUESTION: &str =
    "Optional: where will you open Cookie from? Its links to files and apps then work there.";
pub const PAGE_LABEL: &str = "Where you open Cookie";
pub const PAGE_PLACEHOLDER: &str = "https://cookie.example.com";
pub const PAGE_FILLED: &str = "Filled in from the URL you have open now.";
pub const NO_ADDRESS_YET: &str =
    "No URL yet? With Tailscale on both devices, run this and paste the URL it prints:";
pub const PUBLIC_LABEL: &str = "Where other people open your links";
pub const OWN_ADDRESS: &str = "A separate URL";
pub const SAME_ADDRESS: &str = "The same URL";
pub const SAME_WARNING: &str =
    "Your sign-in page is then on the internet too, protected only by your token.";
pub const TUNNEL_LABEL: &str = "Point a tunnel at it";
pub const PUBLIC_URL_LABEL: &str = "Public URL";

/// The keys of `config.toml` the form saves, as the daemon has them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SavedAddress {
    /// `[server] page_url`.
    pub page_url: Option<String>,
    /// `[public] url`.
    pub public_url: Option<String>,
    /// `[public] listen`.
    pub public_listen: Option<String>,
    /// `[server] port`, which a tunnel to the page points at; never saved.
    pub port: Option<u16>,
}

impl SavedAddress {
    /// The address in `config`'s `config.toml`; none when that is malformed
    /// or absent.
    #[must_use]
    pub fn of(config: &ConfigGetResult) -> Self {
        let table = config
            .documents
            .iter()
            .find(|document| document.path == "config.toml")
            .and_then(|document| document.text.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let value = |section: &str, key: &str| table.get(section).and_then(|table| table.get(key));
        let text = |section, key| {
            value(section, key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        };
        Self {
            page_url: text("server", "page_url"),
            public_url: text("public", "url"),
            public_listen: text("public", "listen"),
            port: value("server", "port")
                .and_then(toml::Value::as_integer)
                .and_then(|port| u16::try_from(port).ok()),
        }
    }

    /// [`Self::of`], unless the file was edited by hand since the daemon
    /// applied it: then it does not say what the daemon uses.
    #[must_use]
    pub fn applied(config: &ConfigGetResult) -> Option<Self> {
        (config.revision == config.status.applied_revision).then(|| Self::of(config))
    }

    /// Whether links have an address of the user's.
    #[must_use]
    pub const fn is_set(&self) -> bool {
        self.page_url.is_some() || self.public_url.is_some()
    }

    /// The base share links and webhook URLs are built on.
    #[must_use]
    pub fn share_base(&self) -> Option<&str> {
        self.public_url.as_deref().or(self.page_url.as_deref())
    }

    /// The changes that make these keys `wanted`'s.
    #[must_use]
    pub fn changes_to(&self, wanted: &Self) -> Vec<ConfigChange> {
        self.differing(wanted)
            .map(|(section, key, value)| ConfigChange::Set {
                key: vec![section.to_owned(), key.to_owned()],
                value: value.into(),
            })
            .collect()
    }

    fn differing<'a>(
        &'a self,
        wanted: &'a Self,
    ) -> impl Iterator<Item = (&'static str, &'static str, Option<&'a str>)> {
        [
            ("server", "page_url", &self.page_url, &wanted.page_url),
            ("public", "url", &self.public_url, &wanted.public_url),
            (
                "public",
                "listen",
                &self.public_listen,
                &wanted.public_listen,
            ),
        ]
        .into_iter()
        .filter(|(_, _, now, wanted)| now != wanted)
        .map(|(section, key, _, wanted)| (section, key, wanted.as_deref()))
    }

    /// The check of `field`'s address, when it has one.
    #[must_use]
    pub fn check(&self, field: AddressField) -> Option<AddressCheckParams> {
        Some(match field {
            AddressField::Page => AddressCheckParams {
                url: self.page_url.clone()?,
                listen: None,
            },
            AddressField::Public => AddressCheckParams {
                url: self.public_url.clone()?,
                listen: self.public_listen.clone(),
            },
        })
    }
}

/// The two addresses the form asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddressField {
    Page,
    Public,
}

/// Where the user opens Cookie from.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AddressAnswer {
    #[default]
    ThisComputer,
    MyDevices,
    OtherPeople,
}

impl AddressAnswer {
    pub const ALL: [Self; 3] = [Self::ThisComputer, Self::MyDevices, Self::OtherPeople];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ThisComputer => "Only this computer",
            Self::MyDevices => "My other devices too",
            Self::OtherPeople => "Other people too",
        }
    }

    #[must_use]
    pub const fn about(self) -> &'static str {
        match self {
            Self::ThisComputer => "Nothing to set up. You can change this later in Settings.",
            Self::MyDevices => "A phone or another computer, over Tailscale or a tunnel.",
            Self::OtherPeople => {
                "Share files and sessions with a link, and let services like GitHub wake an agent."
            }
        }
    }
}

/// The form as the user fills it in.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AddressForm {
    /// What the daemon has.
    pub saved: SavedAddress,
    pub answer: AddressAnswer,
    pub page_url: String,
    /// `page_url` is the address the client has open, not one the user gave.
    pub page_filled: bool,
    /// Links have an address of their own, not the page's.
    pub own_address: bool,
    pub public_url: String,
}

impl AddressForm {
    /// The form as `saved` answers it, on a page opened at `opened`, which
    /// fills in a missing address unless it is this computer's own.
    #[must_use]
    pub fn new(saved: SavedAddress, opened: Option<&str>) -> Self {
        let filled = opened
            .filter(|_| saved.page_url.is_none())
            .filter(|opened| !is_loopback(opened))
            .map(|opened| opened.trim_end_matches('/').to_owned());
        Self {
            answer: if saved.public_url.is_some() || saved.public_listen.is_some() {
                AddressAnswer::OtherPeople
            } else if saved.page_url.is_some() {
                AddressAnswer::MyDevices
            } else {
                AddressAnswer::ThisComputer
            },
            page_filled: filled.is_some(),
            page_url: filled
                .or_else(|| saved.page_url.clone())
                .unwrap_or_default(),
            own_address: true,
            public_url: saved.public_url.clone().unwrap_or_default(),
            saved,
        }
    }

    /// The port the public paths listen on by themselves: the one there is,
    /// else the usual one. None while the form keeps a public address the
    /// daemon serves without such a port.
    #[must_use]
    pub fn listen(&self) -> Option<String> {
        self.saved.public_listen.clone().or_else(|| {
            let kept =
                self.saved.public_url.is_some() && self.saved.public_url == given(&self.public_url);
            (!kept).then(|| PUBLIC_LISTEN.to_owned())
        })
    }

    /// The keys as the form's answer wants them.
    #[must_use]
    pub fn wanted(&self) -> SavedAddress {
        let own = self.answer == AddressAnswer::OtherPeople && self.own_address;
        SavedAddress {
            page_url: given(&self.page_url).filter(|_| self.answer != AddressAnswer::ThisComputer),
            public_url: given(&self.public_url).filter(|_| own),
            public_listen: self.listen().filter(|_| own),
            port: self.saved.port,
        }
    }

    /// The command that gives the page an address on a tailnet.
    #[must_use]
    pub fn serve_command(&self) -> String {
        format!(
            "tailscale serve --bg {}",
            self.saved.port.unwrap_or(DAEMON_PORT)
        )
    }
}

/// `text` without its surrounding spaces; none when nothing is left.
fn given(text: &str) -> Option<String> {
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// Whether `url` opens only on the computer it is opened on.
fn is_loopback(url: &str) -> bool {
    let host = crate::shares::host_of(url);
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// The programs whose lines the form shows for the public port.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tunnel {
    #[default]
    Cloudflared,
    Funnel,
}

impl Tunnel {
    pub const ALL: [Self; 2] = [Self::Cloudflared, Self::Funnel];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cloudflared => "cloudflared",
            Self::Funnel => "Tailscale Funnel",
        }
    }

    /// What points it at `listen`.
    #[must_use]
    pub fn lines(self, listen: &str) -> String {
        let target = target(listen);
        match self {
            Self::Cloudflared => {
                format!("- hostname: share.example.com\n  service: http://{target}")
            }
            Self::Funnel => format!("tailscale funnel --bg --https=8443 {target}"),
        }
    }

    /// Where its lines go, when they are no command.
    #[must_use]
    pub const fn note(self) -> Option<&'static str> {
        match self {
            Self::Cloudflared => {
                Some("Under ingress in the tunnel's config.yml, above the last rule.")
            }
            Self::Funnel => None,
        }
    }

    #[must_use]
    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::Cloudflared => "https://share.example.com",
            Self::Funnel => "https://host.tailnet.ts.net:8443",
        }
    }
}

/// `listen` as a program on the same computer opens it.
fn target(listen: &str) -> String {
    match listen.parse::<std::net::SocketAddr>() {
        Ok(address) if address.ip().is_unspecified() => format!("127.0.0.1:{}", address.port()),
        _ => listen.to_owned(),
    }
}

/// The port of `listen`.
#[must_use]
pub fn port_of(listen: &str) -> &str {
    listen.rsplit_once(':').map_or(listen, |(_, port)| port)
}

/// Why an address of its own is the better one.
#[must_use]
pub fn own_address_note(listen: &str) -> String {
    format!(
        "Recommended. Port {} serves only share links and webhooks, so your sign-in page stays off the internet.",
        port_of(listen)
    )
}

/// What a check of `field`'s address found: whether it is good, and why not.
#[must_use]
pub fn check_text(
    field: AddressField,
    asked: &AddressCheckParams,
    result: &AddressCheckResult,
) -> (bool, String) {
    let text = match result.outcome {
        AddressCheckOutcome::Reached => {
            return (
                true,
                match field {
                    AddressField::Page => "This URL reaches this Cookie.",
                    AddressField::Public => "Share links work at this URL.",
                }
                .into(),
            );
        }
        AddressCheckOutcome::NoAnswer => "Nothing answered there. If the tunnel is running, your network may not let this computer open its own URL, so try it on your phone.".into(),
        AddressCheckOutcome::Other
            if result
                .status
                .is_some_and(|status| matches!(status, 300..=399 | 401 | 403)) =>
        {
            "This URL asks for a sign-in first, as Cloudflare Access does, so the check cannot see past it.".into()
        }
        AddressCheckOutcome::CannotListen => format!(
            "Port {} is in use by another program.",
            port_of(asked.listen.as_deref().unwrap_or_default())
        ),
        AddressCheckOutcome::Other | AddressCheckOutcome::Unknown => {
            "Something answered, but not this Cookie. Check where the tunnel points.".into()
        }
    };
    (false, text)
}

/// Saves `wanted` over what the daemon has now, and says what changed, one
/// line each: nothing when it has it all.
///
/// # Errors
///
/// Why the daemon refused it.
pub async fn save(client: &Client, wanted: &SavedAddress) -> Result<Vec<String>, String> {
    let config = client
        .get_config()
        .await
        .map_err(|error| error.to_string())?;
    let saved = SavedAddress::of(&config);
    let changes = saved.changes_to(wanted);
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = saved
        .differing(wanted)
        .map(|(section, key, value)| match value {
            Some(value) => format!("Set [{section}] {key} to {value}"),
            None => format!("Removed [{section}] {key}"),
        })
        .collect::<Vec<_>>();
    let applied = client
        .apply_config(ConfigApplyParams {
            expected_revision: config.revision,
            changes,
        })
        .await;
    match ConfigApplyOutcome::from_result(applied) {
        ConfigApplyOutcome::Applied(status) => {
            // The port that could not be opened, if so.
            lines.extend(
                status
                    .diagnostics
                    .into_iter()
                    .filter(|diagnostic| diagnostic.starts_with("`[public] listen`")),
            );
            Ok(lines)
        }
        ConfigApplyOutcome::Refused { detail, .. } => Err(detail),
        ConfigApplyOutcome::Failed(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn saved(page: Option<&str>, public: Option<&str>, listen: Option<&str>) -> SavedAddress {
        SavedAddress {
            page_url: page.map(str::to_owned),
            public_url: public.map(str::to_owned),
            public_listen: listen.map(str::to_owned),
            port: None,
        }
    }

    /// The form's changes as `(key, value)`.
    fn changes(form: &AddressForm) -> Vec<(String, Value)> {
        form.saved
            .changes_to(&form.wanted())
            .into_iter()
            .map(|change| match change {
                ConfigChange::Set { key, value } => (key.join("."), value),
                other => panic!("not a set: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_form_left_alone_changes_nothing() {
        for (case, answer) in [
            (saved(None, None, None), AddressAnswer::ThisComputer),
            (
                saved(Some("https://c"), None, None),
                AddressAnswer::MyDevices,
            ),
            (
                saved(Some("https://c"), Some("https://s"), Some("127.0.0.1:9")),
                AddressAnswer::OtherPeople,
            ),
            // The public address of a daemon that serves it on its own port.
            (
                saved(None, Some("https://s"), None),
                AddressAnswer::OtherPeople,
            ),
            (
                saved(None, None, Some("127.0.0.1:9")),
                AddressAnswer::OtherPeople,
            ),
        ] {
            for opened in [None, Some("http://127.0.0.1:7419/")] {
                let form = AddressForm::new(case.clone(), opened);
                assert_eq!(form.answer, answer, "{case:?}");
                assert_eq!(changes(&form), [], "{case:?}");
            }
        }
        // An address filled in from the page is saved only once asked for.
        let mut form = AddressForm::new(saved(None, None, None), Some("https://c.example/"));
        assert!(form.page_filled);
        assert_eq!(changes(&form), []);
        form.answer = AddressAnswer::MyDevices;
        assert_eq!(
            changes(&form),
            [("server.page_url".into(), json!("https://c.example"))]
        );
    }

    #[test]
    fn the_page_fills_in_only_an_address_other_computers_can_open() {
        for opened in [
            "http://127.0.0.1:7419/",
            "http://localhost:7419/",
            "http://[::1]:7419/",
        ] {
            assert!(!AddressForm::new(saved(None, None, None), Some(opened)).page_filled);
        }
        let kept = AddressForm::new(saved(Some("https://c"), None, None), Some("https://other/"));
        assert_eq!(
            (kept.page_filled, kept.page_url.as_str()),
            (false, "https://c")
        );
    }

    #[test]
    fn each_answer_saves_its_keys_and_removes_the_others() {
        let mut form = AddressForm::new(saved(None, None, None), None);
        form.page_url = " https://c ".into();
        form.public_url = "https://s".into();
        assert_eq!(changes(&form), [], "this computer");
        form.answer = AddressAnswer::MyDevices;
        assert_eq!(
            changes(&form),
            [("server.page_url".into(), json!("https://c"))]
        );
        form.answer = AddressAnswer::OtherPeople;
        assert_eq!(
            changes(&form),
            [
                ("server.page_url".into(), json!("https://c")),
                ("public.url".into(), json!("https://s")),
                ("public.listen".into(), json!(PUBLIC_LISTEN)),
            ]
        );
        form.own_address = false;
        assert_eq!(
            changes(&form),
            [("server.page_url".into(), json!("https://c"))]
        );

        let mut form = AddressForm::new(
            saved(Some("https://c"), Some("https://s"), Some("127.0.0.1:9")),
            None,
        );
        form.public_url = "https://t".into();
        assert_eq!(
            changes(&form),
            [("public.url".into(), json!("https://t"))],
            "the port there is stays"
        );
        form.answer = AddressAnswer::MyDevices;
        assert_eq!(
            changes(&form),
            [
                ("public.url".into(), Value::Null),
                ("public.listen".into(), Value::Null),
            ]
        );
        form.answer = AddressAnswer::ThisComputer;
        assert_eq!(changes(&form).len(), 3);
    }

    #[test]
    fn a_new_public_address_opens_the_public_port() {
        let mut form = AddressForm::new(saved(None, Some("https://s"), None), None);
        assert_eq!(form.listen(), None);
        form.public_url = "https://t".into();
        assert_eq!(form.listen().as_deref(), Some(PUBLIC_LISTEN));
        let check = form.wanted().check(AddressField::Public).unwrap();
        assert_eq!(check.listen.as_deref(), Some(PUBLIC_LISTEN));
    }

    #[test]
    fn a_tunnel_points_at_this_computer() {
        assert!(
            Tunnel::Funnel
                .lines("0.0.0.0:81")
                .ends_with(" 127.0.0.1:81")
        );
        assert!(
            Tunnel::Funnel
                .lines("127.0.0.1:81")
                .ends_with(" 127.0.0.1:81")
        );
    }

    #[test]
    fn the_address_is_read_from_the_file_only_while_it_is_applied() {
        let text = "[server]\npage_url = \"https://c\"\nport = 81\n[public]\nurl = \"https://s\"\n";
        let revision = |digit: &str| format!("sha256:{}", digit.repeat(64));
        let config = |applied: &str| -> ConfigGetResult {
            serde_json::from_value(json!({
                "revision": revision("1"),
                "documents": [{ "path": "config.toml", "text": text, "fingerprint": revision("2") }],
                "status": { "applied_revision": revision(applied) },
            }))
            .unwrap()
        };
        let read = SavedAddress::applied(&config("1")).unwrap();
        assert_eq!(read.share_base(), Some("https://s"));
        assert_eq!(read.port, Some(81));
        assert!(read.is_set());
        assert_eq!(SavedAddress::applied(&config("3")), None);
    }
}
