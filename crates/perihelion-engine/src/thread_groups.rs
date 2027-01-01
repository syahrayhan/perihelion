//! Thread groups (beta), as in T3 Code: named sets of chats the sidebar lists
//! together. A group never changes a chat's project or folder.

use perihelion_core::{ThreadId, now_ms};
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::project_meta::checked_icon;
use crate::{Engine, Error, ProjectIcon, Result};

pub use perihelion_store::ThreadGroup;

const NAME_MAX: usize = 80;
/// Characters of a group id an agent may bring.
const ID_MAX: usize = 64;

pub(crate) const GROUPS_OFF: &str = "Thread groups is off on this machine. The user can turn it on \
    in its Settings → Labs.";

/// `text` as a group's name: one line within the length limit. Empty when
/// nothing is left of it.
pub fn thread_group_name(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let name: String = words.join(" ").chars().take(NAME_MAX).collect();
    name.trim_end().to_owned()
}

/// The icon chosen for `group`, an emoji or a monogram.
pub fn thread_group_icon(group: &ThreadGroup) -> Option<ProjectIcon> {
    serde_json::from_str(group.icon.as_deref()?).ok()
}

fn named(text: &str) -> Result<String> {
    let name = thread_group_name(text);
    if name.is_empty() {
        return Err(Error::Invalid("a thread group needs a name".into()));
    }
    Ok(name)
}

impl Engine {
    /// Every group with someone in it, the newest first. Read whether or not
    /// Thread groups is on; the caller asks that.
    pub fn thread_groups(&self) -> Result<Vec<ThreadGroup>> {
        Ok(self.inner.store.list_thread_groups()?)
    }

    /// A new group of `members`, taking them out of the one they were in.
    pub fn create_thread_group(&self, name: &str, members: &[ThreadId]) -> Result<()> {
        let name = named(name)?;
        let id = ThreadId::generate().to_string();
        self.inner
            .store
            .create_thread_group(&id, &name, &self.can_group(members)?, now_ms())?;
        Ok(())
    }

    pub fn join_thread_group(&self, id: &str, members: &[ThreadId]) -> Result<()> {
        let members = self.can_group(members)?;
        self.inner.store.join_thread_group(id, &members, now_ms())?;
        Ok(())
    }

    pub fn leave_thread_group(&self, members: &[ThreadId]) -> Result<()> {
        Ok(self.inner.store.leave_thread_group(members)?)
    }

    pub fn rename_thread_group(&self, id: &str, name: &str) -> Result<()> {
        let name = named(name)?;
        Ok(self.inner.store.rename_thread_group(id, &name)?)
    }

    /// Gives the group `id` an emoji or monogram; `None` takes it away.
    pub fn set_thread_group_icon(&self, id: &str, icon: Option<ProjectIcon>) -> Result<()> {
        let json = checked_icon(icon)?
            .map(|icon| serde_json::to_string(&icon))
            .transpose()
            .map_err(|e| Error::Invalid(format!("couldn't save the icon: {e}")))?;
        Ok(self
            .inner
            .store
            .set_thread_group_icon(id, json.as_deref())?)
    }

    pub fn dissolve_thread_group(&self, id: &str) -> Result<()> {
        Ok(self.inner.store.dissolve_thread_group(id)?)
    }

    /// `thread_group`, after T3 Code's: puts `chat` in the group it names,
    /// making that one when there is none, or takes it out. Moving a chat
    /// from one group to another is two calls.
    pub(crate) fn group_for_agent(
        &self,
        chat: &ThreadId,
        action: &str,
        args: &Value,
    ) -> std::result::Result<AgentAnswer, String> {
        let failed = |e: Error| e.to_string();
        if !matches!(action, "group" | "ungroup") {
            return Err("action is group or ungroup.".into());
        }
        if self.subagent(chat).map_err(failed)?.is_some() {
            return Err("A delegated task stays under its parent; it joins no group.".into());
        }
        let groups = self.thread_groups().map_err(failed)?;
        let current = groups.iter().find(|group| group.members.contains(chat));
        let chats = std::slice::from_ref(chat);
        let group = if action == "ungroup" {
            self.leave_thread_group(chats).map_err(failed)?;
            Value::Null
        } else {
            let id = args["group"]["id"].as_str().unwrap_or("");
            let name = thread_group_name(args["group"]["name"].as_str().unwrap_or(""));
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            if id.is_empty() || id.len() > ID_MAX || !id.chars().all(plain) || name.is_empty() {
                return Err("group requires `group` with an id and name; the id is a UUID.".into());
            }
            // Checked before anything is written.
            let icon = match &args["group"]["icon"] {
                Value::Null => None,
                icon => serde_json::from_value::<ProjectIcon>(icon.clone())
                    .ok()
                    .and_then(|icon| checked_icon(Some(icon)).ok())
                    .ok_or(
                        "icon is {\"emoji\": \"…\"} or \
                         {\"monogram\": {\"letters\": \"AB\", \"color\": 0}}.",
                    )?,
            };
            // As for the name, joining a group takes it as it is.
            let ours = current.is_some() || !groups.iter().any(|group| group.id == id);
            let name = match (current, groups.iter().find(|group| group.id == id)) {
                (Some(current), _) if current.id != id => {
                    return Err(format!(
                        "Chat is already in the group \"{}\" ({}). Use ungroup first to move it.",
                        current.name, current.id
                    ));
                }
                (Some(_), _) => {
                    self.rename_thread_group(id, &name).map_err(failed)?;
                    name
                }
                (None, Some(joined)) => {
                    self.join_thread_group(id, chats).map_err(failed)?;
                    joined.name.clone()
                }
                (None, None) => {
                    self.inner
                        .store
                        .create_thread_group(id, &name, chats, now_ms())
                        .map_err(|e| e.to_string())?;
                    name
                }
            };
            if ours && icon.is_some() {
                self.set_thread_group_icon(id, icon).map_err(failed)?;
            }
            let icon = (self.thread_groups().map_err(failed)?.iter())
                .find(|group| group.id == id)
                .and_then(thread_group_icon);
            json!({"id": id, "name": name, "icon": icon})
        };
        Ok(AgentAnswer::with(
            json!({"chatId": chat.to_string(), "group": group}),
            vec![AgentEffect::Reload],
        ))
    }

    /// `members` without the agents' own subagents, which stay under their
    /// parent.
    fn can_group(&self, members: &[ThreadId]) -> Result<Vec<ThreadId>> {
        let mut grouped = Vec::new();
        for id in members {
            if self.subagent(id)?.is_none() {
                grouped.push(id.clone());
            }
        }
        Ok(grouped)
    }

    /// A fork of `source`, or a chat its agent started, joins its group; with
    /// none, the two join a new one named after `source`. Only while Thread
    /// groups is on. The new chat is fine without, so a failure is only logged.
    pub fn group_started_thread(&self, source: &ThreadId, started: &ThreadId) {
        if let Err(error) = self.try_group_started(source, started) {
            log::warn!("couldn't group {started} with {source}: {error}");
        }
    }

    fn try_group_started(&self, source: &ThreadId, started: &ThreadId) -> Result<()> {
        if !self.settings()?.thread_groups_enabled || self.subagent(source)?.is_some() {
            return Ok(());
        }
        let groups = self.thread_groups()?;
        match groups.iter().find(|group| group.members.contains(source)) {
            Some(group) => self.join_thread_group(&group.id, std::slice::from_ref(started)),
            None => {
                let title = self.thread_of(source)?.title;
                let title = match thread_group_name(&title) {
                    name if name.is_empty() => "Thread group".to_owned(),
                    name => name,
                };
                self.create_thread_group(&title, &[source.clone(), started.clone()])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::{Project, Thread};

    use super::*;
    use crate::Isolation;

    fn chats(names: &[&str]) -> (tempfile::TempDir, Engine, Project, Vec<Thread>) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let chats = names
            .iter()
            .map(|name| {
                engine
                    .create_thread(&project.id, name, Isolation::ProjectRoot)
                    .unwrap()
            })
            .collect();
        (dir, engine, project, chats)
    }

    fn listed(engine: &Engine) -> Vec<(String, Vec<ThreadId>)> {
        engine
            .thread_groups()
            .unwrap()
            .into_iter()
            .map(|group| (group.name, group.members))
            .collect()
    }

    #[test]
    fn a_chat_is_in_one_group_and_an_empty_group_is_gone() {
        let (_dir, engine, _, chats) = chats(&["a", "b", "c"]);
        let [a, b, c] = [0, 1, 2].map(|at| chats[at].id.clone());
        engine
            .create_thread_group("  Ship\n it\u{7} ", &[a.clone(), b.clone()])
            .unwrap();
        assert_eq!(
            listed(&engine),
            [("Ship it".into(), vec![a.clone(), b.clone()])]
        );
        let first = engine.thread_groups().unwrap()[0].id.clone();
        engine
            .create_thread_group("Later", std::slice::from_ref(&a))
            .unwrap();
        engine
            .join_thread_group(&first, &[c.clone(), b.clone()])
            .unwrap();
        // The newest group first, and members in the order they joined.
        assert_eq!(
            listed(&engine),
            [
                ("Later".into(), vec![a.clone()]),
                ("Ship it".into(), vec![b.clone(), c.clone()]),
            ]
        );
        engine
            .join_thread_group(&first, std::slice::from_ref(&a))
            .unwrap();
        assert_eq!(listed(&engine).len(), 1);
        engine.rename_thread_group(&first, "Shipped").unwrap();
        assert!(engine.rename_thread_group(&first, " \t ").is_err());
        engine.delete_thread(&b, false).unwrap();
        engine.leave_thread_group(std::slice::from_ref(&c)).unwrap();
        assert_eq!(listed(&engine), [("Shipped".into(), vec![a.clone()])]);
        engine.dissolve_thread_group(&first).unwrap();
        assert!(listed(&engine).is_empty());
        assert_eq!(engine.threads(&chats[0].project_id).unwrap().len(), 2);
        assert!(engine.create_thread_group("", &[a]).is_err());
    }

    #[test]
    fn a_group_keeps_its_icon_until_it_is_gone() {
        let (_dir, engine, _, chats) = chats(&["a", "b"]);
        let a = chats[0].id.clone();
        let icon = |engine: &Engine| thread_group_icon(&engine.thread_groups().unwrap()[0]);
        let ask = |icon: Value| {
            engine.group_for_agent(
                &a,
                "group",
                &json!({"group": {"id": "g1", "name": "Ship", "icon": icon}}),
            )
        };
        assert!(ask(json!({"image": "/etc/passwd"})).is_err());
        assert!(ask(json!({"emoji": "no"})).is_err());
        assert!(listed(&engine).is_empty());
        ask(json!({"emoji": "🚀"})).unwrap();
        assert_eq!(icon(&engine), Some(ProjectIcon::Emoji("🚀".into())));
        ask(json!({"monogram": {"letters": "ab", "color": 3}})).unwrap();
        let monogram = ProjectIcon::Monogram {
            letters: "ab".into(),
            color: Some(3),
        };
        assert_eq!(icon(&engine), Some(monogram));
        engine.set_thread_group_icon("g1", None).unwrap();
        assert_eq!(icon(&engine), None);
        ask(json!({"emoji": "🚀"})).unwrap();
        engine.leave_thread_group(std::slice::from_ref(&a)).unwrap();
        let left = engine.inner.store.get_setting("thread_group_icon.g1");
        assert_eq!(left.unwrap(), None);
    }

    #[test]
    fn a_fork_or_a_started_chat_joins_only_while_groups_are_on() {
        let (_dir, engine, project, chats) = chats(&["Fix login", "other"]);
        let source = chats[0].id.clone();
        engine.group_started_thread(&source, &chats[1].id);
        assert!(listed(&engine).is_empty());
        engine
            .update_settings(|s| s.thread_groups_enabled = true)
            .unwrap();
        let fork = engine.fork_thread(&source, None, "fork").unwrap().id;
        engine.group_started_thread(&source, &fork);
        let started = engine
            .create_thread_from(&project.id, "started", Isolation::ProjectRoot, Some(&fork))
            .unwrap()
            .id;
        assert_eq!(
            listed(&engine),
            [(
                "Fix login".into(),
                vec![source.clone(), fork.clone(), started]
            )]
        );
        // Taken out, it stays out; the next it starts gets a group with it.
        engine
            .leave_thread_group(std::slice::from_ref(&source))
            .unwrap();
        engine.group_started_thread(&source, &chats[1].id);
        assert_eq!(listed(&engine)[0].1, [source, chats[1].id.clone()]);
        assert_eq!(listed(&engine).len(), 2);
    }
}
