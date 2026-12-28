use super::{Paths, SKILL, object, read, write};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) struct Plan {
    skill: Option<String>,
    settings: Option<String>,
    updated: Value,
    record: Value,
}

fn contains_claude_hook(group: &Value) -> bool {
    let Some(commands) = group["hooks"].as_array() else {
        return false;
    };
    commands.iter().any(|cmd| {
        cmd["command"].as_str().is_some_and(|c| {
            c.ends_with(" hook claude")
                || (Path::new(c)
                    .file_stem()
                    .is_some_and(|name| name.eq_ignore_ascii_case("cstm"))
                    && cmd["args"] == json!(["hook", "claude"]))
        })
    })
}

fn configured(settings: &Value, groups: &Value) -> bool {
    settings["disableAllHooks"] != true
        && groups.as_object().unwrap().iter().all(|(event, group)| {
            settings["hooks"][event]
                .as_array()
                .is_some_and(|items| items.contains(group))
        })
}

pub(super) fn inspect(paths: &Paths) -> Value {
    let hooks = read(&paths.claude.join("settings.json"))
        .and_then(|s| object(s.as_deref()))
        .is_ok_and(|settings| configured(&settings, &paths.claude_hooks()));
    let skill = read(&paths.claude_skill()).is_ok_and(|s| s.as_deref() == Some(SKILL));
    json!({"hooks":hooks,"skill":skill})
}

pub(super) fn plan(paths: &Paths, state: &Value) -> Result<Plan> {
    ensure!(
        paths.claude.is_absolute(),
        "CLAUDE_CONFIG_DIR must be absolute"
    );
    ensure!(
        state.get("claude_dir").is_none() || state["claude_dir"] == json!(paths.claude),
        "Claude Code is already managed in a different profile"
    );
    let skill = read(&paths.claude_skill())?;
    ensure!(
        skill.is_none()
            || skill.as_deref() == Some(SKILL)
            || state["claude_skill"].as_str() == skill.as_deref(),
        "existing Claude Code skill differs"
    );
    let settings = read(&paths.claude.join("settings.json"))?;
    let mut updated = object(settings.as_deref())?;
    ensure!(
        updated["disableAllHooks"] != true,
        "Claude Code hooks are disabled"
    );
    let mut record = state["claude_hooks"].clone();
    let groups = paths.claude_hooks();
    if !record.is_null() {
        ensure!(
            record["groups"] == groups && configured(&updated, &groups),
            "managed Claude Code hooks changed or are missing"
        );
    } else {
        let created_hooks = updated.get("hooks").is_none();
        if created_hooks {
            updated["hooks"] = json!({});
        }
        let hooks = updated["hooks"]
            .as_object_mut()
            .context("invalid Claude Code hooks")?;
        let mut created = vec![];
        for (event, group) in groups.as_object().unwrap() {
            if !hooks.contains_key(event) {
                created.push(event);
            }
            let entries = hooks
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("invalid Claude Code hook list")?;
            ensure!(
                !entries.iter().any(contains_claude_hook),
                "unmanaged Claude Code hook already exists for {event}"
            );
            entries.push(group.clone());
        }
        record = json!({"groups":groups,"created":created,"created_hooks":created_hooks,"created_file":settings.is_none()});
    }
    Ok(Plan {
        skill,
        settings,
        updated,
        record,
    })
}

impl Plan {
    pub(super) fn apply(self, paths: &Paths, manifest: &Path, state: &mut Value) -> Result<()> {
        if self.skill.as_deref() != Some(SKILL) {
            write(&paths.claude_skill(), self.skill.as_deref(), SKILL)?;
            state["claude_dir"] = json!(paths.claude);
            state["claude_skill"] = json!(SKILL);
            paths.save_file(manifest, state, "claude_skill")?;
        }
        if state.get("claude_hooks").is_none() {
            write(
                &paths.claude.join("settings.json"),
                self.settings.as_deref(),
                &(serde_json::to_string_pretty(&self.updated)? + "\n"),
            )?;
            state["claude_dir"] = json!(paths.claude);
            state["claude_hooks"] = self.record;
            paths.save_file(manifest, state, "claude_hooks")?;
        }
        Ok(())
    }
}

// Keep other commands, including those registered for the same event.
pub(super) fn remove_hooks(paths: &Paths, record: &Value) -> Result<bool> {
    let file = paths.claude.join("settings.json");
    let raw = read(&file)?;
    let mut settings = object(raw.as_deref())?;
    let Some(hooks) = settings["hooks"].as_object_mut() else {
        return Ok(settings.get("hooks").is_some());
    };
    let mut preserved = false;
    let mut changed = false;
    for (event, group) in record["groups"]
        .as_object()
        .context("invalid Claude Code setup record")?
    {
        let Some(entries) = hooks.get_mut(event) else {
            continue;
        };
        let Some(items) = entries.as_array_mut() else {
            preserved = true;
            continue;
        };
        if let Some(i) = items.iter().position(|item| item == group) {
            items.remove(i);
            changed = true;
            if items.is_empty()
                && record["created"]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(event)))
            {
                hooks.remove(event);
            }
        } else {
            preserved = true;
        }
    }
    if !changed {
        return Ok(preserved);
    }
    if hooks.is_empty() && record["created_hooks"] == true {
        settings.as_object_mut().unwrap().remove("hooks");
    }
    if settings == json!({}) && record["created_file"] == true {
        ensure!(
            read(&file)? == raw,
            "Claude Code settings changed during removal"
        );
        fs::remove_file(file)?;
    } else {
        write(
            &file,
            raw.as_deref(),
            &(serde_json::to_string_pretty(&settings)? + "\n"),
        )?;
    }
    Ok(preserved)
}
