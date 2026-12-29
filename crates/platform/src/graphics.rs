use crate::{api::Bootstrap, steam::Game};
use anyhow::{Context, Result, ensure};
use gwp::{ComponentFile, Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(from = "StoredGraphics")]
pub struct Graphics {
    pub modules: BTreeMap<String, bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredGraphics {
    modules: Option<BTreeMap<String, bool>>,
    dxvk: Option<bool>,
    cef: Option<bool>,
}
impl From<StoredGraphics> for Graphics {
    fn from(old: StoredGraphics) -> Self {
        // Migrate explicit choices from pre-module settings once. The signed
        // manifest still determines which packages can actually be disabled.
        let modules = old.modules.unwrap_or_else(|| {
            [("grailwar-vulkan", old.dxvk), ("grailwar-cef", old.cef)]
                .into_iter()
                .filter_map(|(id, enabled)| Some((id.into(), enabled?)))
                .collect()
        });
        Self { modules }
    }
}
#[derive(Clone, Debug, Serialize, Default)]
pub struct Adapter {
    pub name: String,
    pub api: String,
    pub driver: String,
    pub supported: bool,
    pub missing: Vec<String>,
}

#[cfg(windows)]
pub fn probe() -> Result<Vec<Adapter>> {
    use ash::{Entry, vk};
    use std::ffi::CStr;
    let root = std::env::var_os("SystemRoot").context("Не найден каталог Windows.")?;
    let loader = std::path::PathBuf::from(root).join("System32/vulkan-1.dll");
    ensure!(loader.is_absolute(), "invalid system path");
    unsafe {
        let entry = Entry::load_from(loader).context("Не найден системный загрузчик Vulkan.")?;
        let api = entry
            .try_enumerate_instance_version()?
            .unwrap_or(vk::API_VERSION_1_0);
        ensure!(
            api >= vk::API_VERSION_1_1,
            "Для диагностики нужен Vulkan 1.1."
        );
        let app = vk::ApplicationInfo::default()
            .application_name(c"GrailWar")
            .api_version(api);
        let instance = entry.create_instance(
            &vk::InstanceCreateInfo::default().application_info(&app),
            None,
        )?;
        let probe = (|| -> Result<Vec<Adapter>> {
            let mut devices = vec![];
            for dev in instance.enumerate_physical_devices()? {
                let props = instance.get_physical_device_properties(dev);
                let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
                let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut f12);
                instance.get_physical_device_features2(dev, &mut features);
                let basic = features.features;
                let exts = instance.enumerate_device_extension_properties(dev)?;
                let mut missing = vec![];
                let v = props.api_version;
                let api = format!(
                    "{}.{}.{}",
                    vk::api_version_major(v),
                    vk::api_version_minor(v),
                    vk::api_version_patch(v)
                );
                if v < vk::make_api_version(0, 1, 4, 0) {
                    missing.push("Vulkan 1.4".into())
                }
                if props.device_type == vk::PhysicalDeviceType::CPU {
                    missing.push("Аппаратный GPU".into())
                }
                if props.limits.max_push_constants_size < 256 {
                    missing.push("pushConstants 256".into())
                }
                for (flag, label) in [
                    (f12.descriptor_indexing, "descriptorIndexing"),
                    (f12.shader_int8, "shaderInt8"),
                    (basic.shader_int16, "shaderInt16"),
                    (basic.shader_int64, "shaderInt64"),
                    (f12.scalar_block_layout, "scalarBlockLayout"),
                ] {
                    if flag == 0 {
                        missing.push(label.to_string())
                    }
                }
                for required in [
                    "VK_EXT_depth_clip_enable",
                    "VK_KHR_maintenance5",
                    "VK_KHR_maintenance6",
                    "VK_KHR_load_store_op_none",
                    "VK_EXT_robustness2",
                    "VK_EXT_transform_feedback",
                    "VK_KHR_swapchain",
                ] {
                    if !exts.iter().any(|p| {
                        CStr::from_ptr(p.extension_name.as_ptr()).to_bytes() == required.as_bytes()
                    }) {
                        missing.push(required.into())
                    }
                }
                let d = props.driver_version;
                let driver = if props.vendor_id == 0x10de {
                    if d >> 22 < 575 {
                        missing.push("Драйвер NVIDIA серии 575 или новее".into())
                    }
                    format!(
                        "{}.{}.{}.{}",
                        d >> 22,
                        (d >> 14) & 0xff,
                        (d >> 6) & 0xff,
                        d & 0x3f
                    )
                } else {
                    format!("{d} (Vulkan)")
                };
                devices.push(Adapter {
                    name: CStr::from_ptr(props.device_name.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                    api,
                    driver,
                    supported: missing.is_empty(),
                    missing,
                });
            }
            Ok(devices)
        })();
        instance.destroy_instance(None);
        probe
    }
}
#[cfg(not(windows))]
pub fn probe() -> Result<Vec<Adapter>> {
    anyhow::bail!("Windows required")
}

pub fn allowed_target(s: &str) -> bool {
    gwp::native_path(s)
}
pub type Selected = BTreeMap<String, ComponentFile>;
/// Probe once for the complete selection, including modules still disabled in settings.
pub fn hardware_support(m: &Manifest) -> bool {
    !m.packages.iter().any(needs_vulkan)
        || probe().is_ok_and(|devices| devices.iter().any(|a| a.supported))
}
fn needs_vulkan(pkg: &gwp::Package) -> bool {
    pkg.module
        .as_ref()
        .is_some_and(|v| v.capabilities.iter().any(|c| c == "vulkan14"))
}
pub fn compatibility(
    pkg: &gwp::Package,
    boot: &Bootstrap,
    game: &Game,
    hardware: bool,
) -> Result<()> {
    ensure!(
        boot.gmod_builds
            .as_ref()
            .is_some_and(|builds| builds.contains(&game.build))
            && pkg
                .module
                .as_ref()
                .is_none_or(|m| m.compatible(&game.build)),
        "Не подходит для этой сборки игры."
    );
    ensure!(
        !boot
            .disabled
            .as_ref()
            .is_some_and(|disabled| disabled.contains(&pkg.id)),
        "Модуль временно недоступен."
    );
    ensure!(
        hardware || !needs_vulkan(pkg),
        "Проверьте совместимость видеокарты и обновите драйвер."
    );
    Ok(())
}
pub fn select(m: &Manifest, boot: &Bootstrap, game: &Game) -> Result<Selected> {
    let mut out = Selected::new();
    let hardware = hardware_support(m);
    for pkg in &m.packages {
        compatibility(pkg, boot, game, hardware)?;
        for f in &pkg.files {
            if let Some(mut file) = pkg.component(f) {
                file.original = None;
                ensure!(
                    out.insert(f.path.clone(), file).is_none(),
                    "Конфликт файлов модулей."
                );
            }
        }
    }
    // Only the stock Runtime is accepted from a legacy manifest.
    for c in &m.components {
        if c.kind != "runtime" {
            continue;
        }
        ensure!(
            c.builds.contains(&game.build),
            "Нужна совместимая версия Runtime."
        );
        for f in &c.files {
            ensure!(
                f.target == "garrysmod/lua/bin/gmcl_grailwar_win64.dll"
                    && out.insert(f.target.clone(), f.clone()).is_none(),
                "Недопустимый файл Runtime."
            );
        }
    }
    ensure!(
        out.contains_key("garrysmod/lua/bin/gmcl_grailwar_win64.dll"),
        "Нет совместимого игрового модуля."
    );
    Ok(out)
}
#[test]
fn rejects_engine_override() {
    assert!(!allowed_target("bin/win64/engine.dll"));
    assert!(!allowed_target("bin/win64/locales/../x.pak"));
}
#[test]
fn migrates_only_explicit_legacy_choices() -> Result<()> {
    let old: Graphics = serde_json::from_str(r#"{"dxvk":false,"cef":true}"#)?;
    assert_eq!(
        serde_json::to_value(old)?,
        serde_json::json!({"modules":{"grailwar-vulkan":false,"grailwar-cef":true}})
    );
    let recent: Graphics = serde_json::from_str(r#"{"modules":{"future":false},"dxvk":true}"#)?;
    assert_eq!(recent.modules, BTreeMap::from([("future".into(), false)]));
    let empty: Graphics = serde_json::from_str("{}")?;
    assert!(empty.modules.is_empty());
    Ok(())
}
