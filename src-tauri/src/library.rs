//! Project navigation and presentation are independent of the job which owns
//! Steam. Only a successful authenticated directory can introduce new cards.
use crate::model::{Feed, JoinTimes, Settings};
use anyhow::{Context, Result, ensure};
use gw_platform::{
    adapter::ProjectContext,
    api::{Bootstrap, ProjectCard, ProjectDirectory},
    catalog::LEGACY_PROJECT,
    projects::valid_project,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Instant};

fn relative(project: &str, file: &str) -> Result<String> {
    ensure!(valid_project(project), "Недопустимый проект.");
    Ok(if project == LEGACY_PROJECT {
        file.into()
    } else {
        format!("projects/{project}/{file}")
    })
}
fn load<T: DeserializeOwned + Default>(root: &Path, id: &str, name: &str, limit: u64) -> T {
    (|| -> Result<T> {
        let path = gwp::safe_join(root, &relative(id, name)?, false)?;
        let file = std::fs::File::open(path)?;
        ensure!(file.metadata()?.len() < limit, "Неверный размер файла.");
        Ok(serde_json::from_reader(std::io::Read::take(file, limit))?)
    })()
    .unwrap_or_default()
}
fn store(root: &Path, id: &str, name: &str, value: &impl Serialize) -> Result<()> {
    let dest = gwp::safe_join(root, &relative(id, name)?, true)?;
    gw_session::atomic(&dest, &serde_json::to_vec_pretty(value)?)
}
pub fn joins(root: &Path, id: &str) -> JoinTimes {
    load(root, id, "join-times.json", 4096)
}
pub fn save_joins(root: &Path, id: &str, times: &JoinTimes) -> Result<()> {
    store(root, id, "join-times.json", times)
}

pub struct Library {
    pub account: String,
    // All GMod projects use the same local Steam folder preference.
    pub steam_revision: u64,
    pub selected: String,
    pub directory: ProjectDirectory,
    pub checked: Option<Instant>,
    pub feeds: BTreeMap<String, Feed>,
    settings: BTreeMap<String, Settings>,
}

impl Library {
    pub fn new(root: &Path, account: String) -> Self {
        let mut library = Self {
            account,
            steam_revision: 0,
            selected: LEGACY_PROJECT.into(),
            directory: ProjectDirectory::legacy(),
            checked: None,
            feeds: BTreeMap::new(),
            settings: BTreeMap::new(),
        };
        library.load_preferences(root, LEGACY_PROJECT);
        library
    }
    fn load_preferences(&mut self, root: &Path, id: &str) {
        if !valid_project(id) {
            return;
        }
        self.settings.entry(id.into()).or_insert_with(|| {
            let settings: Settings = load(root, id, "settings.json", 32768);
            if settings.validate().is_ok() {
                settings
            } else {
                Settings::default()
            }
        });
    }
    pub fn replace(&mut self, root: &Path, directory: ProjectDirectory) {
        // A revoked card must lose its feed, including the cached play right.
        self.feeds.retain(|id, _| {
            self.directory
                .projects
                .iter()
                .find(|p| &p.project_id == id)
                .is_some_and(|p| directory.projects.contains(p))
        });
        self.settings
            .retain(|id, _| directory.projects.iter().any(|p| &p.project_id == id));
        self.directory = directory;
        if self.card(&self.selected).is_none() {
            self.selected = self
                .directory
                .projects
                .iter()
                .find(|p| p.project_id == LEGACY_PROJECT)
                .or_else(|| self.directory.projects.first())
                .map(|p| p.project_id.clone())
                .unwrap_or_default();
        }
        self.load_preferences(root, &self.selected.clone());
    }
    pub fn select(&mut self, root: &Path, id: &str) -> Result<()> {
        ensure!(
            self.card(id).is_some(),
            "Проект недоступен. Обновите список проектов."
        );
        self.load_preferences(root, id);
        self.selected = id.into();
        Ok(())
    }
    pub fn card(&self, id: &str) -> Option<&ProjectCard> {
        self.directory.projects.iter().find(|p| p.project_id == id)
    }
    pub fn require_selected(&self, id: &str) -> Result<&ProjectCard> {
        ensure!(id == self.selected, "Проект изменился.");
        self.card(id).context("Проект недоступен.")
    }
    pub fn context(&self, id: &str) -> Result<ProjectContext> {
        ProjectContext::from_card(self.card(id).context("Проект недоступен.")?)
    }
    pub fn prefs(&self, id: &str) -> Settings {
        self.settings.get(id).cloned().unwrap_or_default()
    }
    pub fn save(&mut self, root: &Path, id: &str, new: Settings) -> Result<()> {
        let card = self.require_selected(id)?;
        new.validate()?;
        ensure!(
            !new.prelaunch || card.capabilities.iter().any(|v| v == "preload"),
            "Быстрый вход недоступен."
        );
        store(root, id, "settings.json", &new)?;
        self.settings.insert(id.into(), new);
        Ok(())
    }
    // Persist the user's intent before deleting any files. Otherwise the next
    // launch could silently reinstall the profile they just removed.
    pub fn disable_auto_install(&mut self, root: &Path, id: &str) -> Result<()> {
        let mut prefs = self.prefs(id);
        prefs.auto_update = false;
        prefs.prelaunch = false;
        self.save(root, id, prefs)
    }
    pub fn feed(&self, id: &str) -> Option<Bootstrap> {
        self.feeds.get(id)?.snapshot()
    }
    pub fn cards(&self) -> Vec<Value> {
        self.directory
            .projects
            .iter()
            .map(|p| {
                json!({
                    "project_id":p.project_id,"game_id":p.game_id,"adapter_id":p.adapter_id,
                    "name":p.name,"game_name":p.game_name,"revision":p.revision,"state":p.state,
                    "cover":p.cover,"cover_hash":p.cover_hash(),"capabilities":p.capabilities
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_keeps_prefs_and_evicts_private_feeds() -> Result<()> {
        let root = std::env::temp_dir().join(gw_platform::identity::random_id());
        std::fs::create_dir(&root)?;
        let mut lib = Library::new(&root, "player".into());
        let mut directory = lib.directory.clone();
        let mut other = directory.projects[0].clone();
        other.project_id = "amber".into();
        other.capabilities = vec!["assignment".into()];
        other.cover_url = Some(format!(
            "{}artwork/{}.webp",
            gw_platform::catalog::CONTENT,
            "a".repeat(64)
        ));
        directory.projects.push(other);
        lib.replace(&root, directory.clone());
        assert!(!serde_json::to_string(&lib.cards())?.contains("https:"));
        lib.select(&root, "amber")?;
        let mut settings = lib.prefs("amber");
        settings.graphics.modules.insert("weather".into(), true);
        settings.server = "snow".into();
        lib.save(&root, "amber", settings.clone())?;
        lib.select(&root, LEGACY_PROJECT)?;
        assert!(lib.prefs(LEGACY_PROJECT).graphics.modules.is_empty());
        assert!(lib.save(&root, "amber", settings).is_err());
        assert!(lib.select(&root, "../other").is_err());
        let mut reopened = Library::new(&root, "player".into());
        reopened.replace(&root, directory);
        reopened.select(&root, "amber")?;
        assert_eq!(reopened.prefs("amber").server, "snow");
        reopened.disable_auto_install(&root, "amber")?;
        assert!(reopened.prefs(LEGACY_PROJECT).auto_update);
        let saved: Settings = load(&root, "amber", "settings.json", 32768);
        assert!(!saved.auto_update && saved.graphics.modules["weather"]);
        reopened.feeds.insert("amber".into(), Feed::default());
        reopened.replace(&root, ProjectDirectory::legacy());
        assert_eq!(reopened.selected, LEGACY_PROJECT);
        assert!(reopened.feeds.is_empty() && reopened.select(&root, "amber").is_err());
        reopened.replace(&root, ProjectDirectory::default());
        assert!(reopened.selected.is_empty() && reopened.cards().is_empty());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
