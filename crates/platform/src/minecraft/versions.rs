use crate::{catalog::LEGACY_PROJECT, projects::valid_project};
use anyhow::{Result, ensure};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
};

pub const MAX_RECIPE: usize = 4 << 20;
const MAX_FILES: usize = 16_384;

// Derived Deserialize also accepts tuples for named structs and externally
// tagged maps for unit variants. Our wire format permits only objects and
// string tags. Preserve the original map so duplicate members remain errors.
struct Named<T>(T);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Named<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Object<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
            type Value = Named<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Named)
            }
        }
        input.deserialize_map(Object(PhantomData))
    }
}

fn tag<'de, D: Deserializer<'de>, T: DeserializeOwned>(input: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(input)?.into_deserializer())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Mojang,
    Project,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Version,
    Client,
    Library,
    Natives,
    AssetIndex,
    Asset,
    ResourcePack,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Java {
    version: String,
    architecture: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MinecraftRecipe {
    schema: u32,
    project_id: String,
    adapter_id: String,
    adapter_version: u32,
    game_version: String,
    java: Named<Java>,
    loader: String,
    files: Vec<Named<Item>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    pub id: String,
    #[serde(deserialize_with = "tag")]
    kind: Kind,
    #[serde(deserialize_with = "tag")]
    source: Source,
    version: String,
    pub sha256: String,
    pub size: u64,
    license_ref: String,
}

impl Item {
    // Nothing in a draft can name a directory, executable, user file or URL.
    pub(super) fn relative(&self) -> String {
        let (directory, extension) = match self.kind {
            Kind::Version => ("versions", "json"),
            Kind::Client => ("client", "jar"),
            Kind::Library => ("libraries", "jar"),
            Kind::Natives => ("natives", "jar"),
            Kind::AssetIndex => ("indexes", "json"),
            Kind::Asset => ("assets", "bin"),
            Kind::ResourcePack => ("resourcepacks", "zip"),
        };
        format!("{directory}/{}.{extension}", self.id)
    }
}

/// A checked draft. No conversion to a signed build, transport job or grant.
pub struct JavaPlan {
    recipe: MinecraftRecipe,
    recipe_id: String,
}

/// Validate version pins across the whole selection while retaining only
/// object identities. The transfer baseline stays fixed at the first draft.
#[derive(Default)]
pub struct RecipeComparison {
    project: Option<String>,
    versions: BTreeMap<(String, String), String>,
    objects: BTreeMap<String, (Source, u64, Kind)>,
    baseline: BTreeSet<String>,
}

#[derive(Serialize)]
pub struct RecipeReport {
    pub recipe_id: String,
    pub project_id: String,
    pub game_version: String,
    pub java_version: String,
    pub files: usize,
    pub total_bytes: u64,
    pub download_bytes: u64,
    pub project_bytes: u64,
    pub licenses: Vec<LicenseSummary>,
}

#[derive(Serialize)]
pub struct LicenseSummary {
    source: Source,
    pub license_ref: String,
    pub files: usize,
    pub bytes: u64,
}

fn number(s: &str) -> bool {
    (1..=6).contains(&s.len())
        && (s == "0" || !s.starts_with('0'))
        && s.bytes().all(|b| b.is_ascii_digit())
}

fn version(s: &str) -> bool {
    s.len() <= 32 && (2..=4).contains(&s.split('.').count()) && s.split('.').all(number)
}

pub fn resolve_version(project: &str, raw: &[u8], os: &str, arch: &str) -> Result<JavaPlan> {
    ensure!(
        os == "windows" && arch == "x86_64",
        "Для проверки выберите Windows x64."
    );
    ensure!(
        valid_project(project)
            && project != LEGACY_PROJECT
            && (1..=MAX_RECIPE).contains(&raw.len()),
        "Проверьте проект и размер рецепта (до 4 МиБ)."
    );
    // Do not surface serde errors: invalid fields from a foreign document may
    // contain credentials, paths or arbitrary command strings.
    let Named(recipe): Named<MinecraftRecipe> = serde_json::from_slice(raw)
        .map_err(|_| anyhow::anyhow!("Проверьте формат рецепта и список допустимых полей."))?;
    ensure!(
        recipe.schema == 2
            && recipe.project_id == project
            && recipe.adapter_id == "minecraft-java"
            && recipe.adapter_version == 1
            && recipe.loader == "vanilla",
        "Ожидается рецепт этого проекта для Minecraft Java Edition без модлоадера."
    );
    ensure!(
        version(&recipe.game_version)
            && !recipe.game_version.starts_with("0.")
            && recipe.java.0.architecture == arch
            && recipe
                .java
                .0
                .version
                .split_once('+')
                .is_some_and(|(v, build)| {
                    !v.starts_with("0.") && version(v) && number(build) && build != "0"
                }),
        "Укажите точную версию игры и сборку Java x64."
    );
    ensure!(
        (1..=MAX_FILES).contains(&recipe.files.len()),
        "Проверьте число файлов рецепта."
    );
    let mut ids = BTreeSet::new();
    let mut objects = BTreeMap::new();
    let mut kinds = BTreeSet::new();
    for Named(file) in &recipe.files {
        ensure!(
            valid_project(&file.id)
                && ids.insert(&file.id)
                && gwp::is_hash(&file.sha256)
                && (1..=gwp::MAX_PART).contains(&file.size)
                && version(&file.version)
                && gwp::valid_id(&file.license_ref),
            "Проверьте ID, версию, размер, SHA-256 и основание использования каждого файла."
        );
        let first = kinds.insert(file.kind);
        let official = file.source == Source::Mojang;
        let matches = match file.kind {
            Kind::Client | Kind::Version => {
                first
                    && official
                    && file.version == recipe.game_version
                    && file.license_ref == "minecraft-eula"
            }
            Kind::AssetIndex => first && official,
            Kind::Library | Kind::Natives | Kind::Asset => official,
            Kind::ResourcePack => !official && file.license_ref != "minecraft-eula",
        };
        ensure!(
            matches,
            "Проверьте источник, версию и назначение файла {}.",
            file.id
        );
        let identity = (file.source, file.size, file.kind, &file.license_ref);
        if let Some(other) = objects.insert(&file.sha256, identity) {
            ensure!(other == identity, "Противоречивое описание одного объекта.");
        }
    }
    ensure!(
        [
            Kind::Version,
            Kind::Client,
            Kind::Library,
            Kind::Natives,
            Kind::AssetIndex,
            Kind::Asset
        ]
        .iter()
        .all(|kind| kinds.contains(kind)),
        "В рецепте отсутствует обязательная часть игры."
    );
    Ok(JavaPlan {
        recipe,
        recipe_id: gwp::digest(raw),
    })
}

impl JavaPlan {
    pub(super) fn items(&self) -> impl Iterator<Item = &Item> {
        self.recipe.files.iter().map(|entry| &entry.0)
    }

    pub(super) fn project(&self) -> &str {
        &self.recipe.project_id
    }

    pub fn check_java(&self, version: &str, architecture: &str) -> Result<()> {
        ensure!(
            version == self.recipe.java.0.version
                && architecture == self.recipe.java.0.architecture,
            "Требуется Java x64 версии {}.",
            self.recipe.java.0.version
        );
        Ok(())
    }

    pub fn classpath(&self) -> Vec<String> {
        [Kind::Library, Kind::Client]
            .into_iter()
            .flat_map(|k| self.items().filter(move |f| f.kind == k))
            .map(Item::relative)
            .collect()
    }

    /// Estimate transfer assuming all of the previous draft's objects exist.
    /// Actual installation would have to verify the bytes independently.
    pub fn report(&self, previous: Option<&Self>) -> Result<RecipeReport> {
        let mut comparison = RecipeComparison::default();
        if let Some(base) = previous {
            comparison.add(base)?;
        }
        comparison.add(self)
    }
}

impl RecipeComparison {
    pub fn add(&mut self, plan: &JavaPlan) -> Result<RecipeReport> {
        ensure!(
            self.project.as_deref().is_none_or(|p| p == plan.project()),
            "Выберите рецепты одного проекта."
        );
        let mut licenses = BTreeMap::new();
        let mut unique = BTreeSet::new();
        let mut report = RecipeReport {
            recipe_id: plan.recipe_id.clone(),
            project_id: plan.project().into(),
            game_version: plan.recipe.game_version.clone(),
            java_version: plan.recipe.java.0.version.clone(),
            files: plan.recipe.files.len(),
            total_bytes: 0,
            project_bytes: 0,
            download_bytes: 0,
            licenses: vec![],
        };
        // All sums are bounded by MAX_FILES * MAX_PART (less than 32 TiB).
        for file in plan.items() {
            ensure!(
                self.versions
                    .get(&(file.id.clone(), file.version.clone()))
                    .is_none_or(|hash| *hash == file.sha256),
                "Изменились байты файла {} без изменения версии.",
                file.id
            );
            let key = (file.source, &file.license_ref);
            let entry = licenses.entry(key).or_insert_with(|| LicenseSummary {
                source: file.source,
                license_ref: file.license_ref.clone(),
                files: 0,
                bytes: 0,
            });
            entry.files += 1;
            if unique.insert(&file.sha256) {
                entry.bytes += file.size;
                report.total_bytes += file.size;
                if file.source == Source::Project {
                    report.project_bytes += file.size;
                }
                if let Some(&v) = self.objects.get(&file.sha256) {
                    ensure!(
                        v == (file.source, file.size, file.kind),
                        "Изменилось назначение объекта."
                    );
                }
                if !self.baseline.contains(&file.sha256) {
                    report.download_bytes += file.size;
                }
            }
        }
        // A rejected draft must not affect later comparisons.
        if self.project.is_none() {
            self.project = Some(plan.project().to_owned());
            self.baseline.extend(unique.into_iter().cloned());
        }
        for file in plan.items() {
            self.versions
                .insert((file.id.clone(), file.version.clone()), file.sha256.clone());
            self.objects
                .insert(file.sha256.clone(), (file.source, file.size, file.kind));
        }
        report.licenses = licenses.into_values().collect();
        Ok(report)
    }
}
