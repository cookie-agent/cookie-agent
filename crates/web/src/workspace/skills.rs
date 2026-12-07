//! `/skills`: the session's skills (`skill.list`), searched, and run with
//! their arguments: `skill.read` checks the skill, then the encoded skill
//! submission is sent as the TUI sends it. And the Skills view: the
//! daemon's skills, or the open session's, and refreshing the official
//! ones (`skill.update`).

use cookie_agent_protocol::{InputDelivery, SkillsGetParams, SkillsListParams};
use leptos::{prelude::*, task::spawn_local};

use super::{Panel, Workspace};

impl Workspace {
    /// Opens `/skills`, searching for `query`.
    pub(super) fn open_skills(self, query: String) {
        if self.selected.get_untracked().is_none() {
            self.status
                .set("select a session before running a skill".into());
            return;
        }
        self.skill_query.set(query);
        self.skill_pick.set(None);
        self.skill_args.set(String::new());
        self.skills.set(None);
        self.panel.set(Some(Panel::Skills));
        self.load_skills();
    }

    /// Reads the viewed session's skills for `/skills`.
    pub(super) fn load_skills(self) {
        // Opened again, maybe on another session: the earlier listing,
        // landing later, is dropped.
        let read = self.begin_read(|reads| &mut reads.skills);
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            let result = client
                .list_skills(SkillsListParams {
                    session: Some(session_id),
                })
                .await
                .map(|result| result.skills)
                .map_err(|error| crate::errors::describe_full(&error));
            if self.read_is_current(|reads| &mut reads.skills, read) {
                self.skills.set(Some(result));
            }
        });
    }

    /// Runs the picked skill with the typed arguments.
    pub fn run_skill(self) {
        let (Some(client), Some(session_id), Some(skill)) = (
            self.client(),
            self.selected.get_untracked(),
            self.skill_pick.get_untracked(),
        ) else {
            return;
        };
        if !self.writable() {
            self.status
                .set("cannot run a skill in a read-only session".into());
            return;
        }
        let name = skill.name;
        let args = self.skill_args.get_untracked();
        self.panel.set(None);
        spawn_local(async move {
            match client
                .get_skill(SkillsGetParams {
                    session: session_id,
                    name: name.clone(),
                    args: args.clone(),
                })
                .await
            {
                Ok(result) if result.skill.user_invocable => {
                    let text = cookie_agent_protocol::encode_skill_submission(&name, &args);
                    let content = cookie_agent_client_state::ComposerInput::text(text.clone())
                        .content()
                        .expect("a skill submission is text");
                    self.send_content(content, InputDelivery::Steer, String::new(), Vec::new());
                }
                Ok(_) => self.status.set("skill is not user-invocable".into()),
                Err(error) => self.status.set(format!(
                    "load skill failed: {}",
                    crate::errors::describe(&error)
                )),
            }
        });
    }
}

impl Workspace {
    /// Reads what the Skills view lists: the open session's skills when it
    /// asks for them and a session is open, else the daemon's own.
    pub fn poll_skill_list(self) {
        let read = self.begin_read(|reads| &mut reads.skill_list);
        let Some(client) = self.client() else {
            return;
        };
        let session_id = self
            .skill_list_session
            .get_untracked()
            .then(|| self.selected.get_untracked())
            .flatten();
        spawn_local(async move {
            let result = client
                .list_skills(SkillsListParams {
                    session: session_id,
                })
                .await
                .map(|result| result.skills)
                .map_err(|error| crate::errors::describe_full(&error));
            if self.read_is_current(|reads| &mut reads.skill_list, read) {
                self.skill_list.set(Some(result));
            }
        });
    }

    /// Lists the open session's skills, or the daemon's.
    pub fn list_session_skills(self, session: bool) {
        self.skill_list_session.set(session);
        self.skill_list.set(None);
        self.poll_skill_list();
    }

    /// Refreshes the official skills now, then reads the list again.
    pub fn update_official_skills(self) {
        let Some(client) = self.client() else {
            return;
        };
        if self.skills_updating.get_untracked() {
            return;
        }
        self.skills_updating.set(true);
        self.skills_update_note.set(None);
        spawn_local(async move {
            let note = match client.update_skills().await {
                Ok(result) => cookie_agent_client_state::skills::update_summary(&result),
                Err(error) => (crate::errors::describe(&error), true),
            };
            self.skills_update_note.set(Some(note));
            self.skills_updating.set(false);
            self.poll_skill_list();
        });
    }
}
