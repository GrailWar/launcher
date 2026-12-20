use crate::{api::Bootstrap, steam::Game};
use anyhow::{Context, Result, ensure};
use gwp::{ComponentFile, Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Graphics {
    pub dxvk: bool,
    pub cef: bool,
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

pub fn target_ok(kind: &str, target: &str) -> bool {
    if !gwp::checked_path(target).is_ok_and(|p| p == target) {
        return false;
    }
    match kind {
        "runtime" => target == "garrysmod/lua/bin/gmcl_grailwar_win64.dll",
        "dxvk" => target == "bin/win64/d3d9.dll",
        "cef" => target.strip_prefix("bin/win64/").is_some_and(|s| {
            matches!(
                s,
                "libcef.dll"
                    | "chrome_elf.dll"
                    | "libegl.dll"
                    | "libglesv2.dll"
                    | "icudtl.dat"
                    | "snapshot_blob.bin"
                    | "v8_context_snapshot.bin"
                    | "resources.pak"
                    | "chrome_100_percent.pak"
                    | "chrome_200_percent.pak"
                    | "html_chromium.dll"
                    | "cef.pak"
                    | "cef_100_percent.pak"
                    | "cef_200_percent.pak"
                    | "cef_extensions.pak"
                    | "devtools_resources.pak"
            ) || (s.starts_with("locales/") && s.ends_with(".pak") && s.matches('/').count() == 1)
        }),
        _ => false,
    }
}
pub fn allowed_target(s: &str) -> bool {
    ["runtime", "dxvk", "cef"]
        .into_iter()
        .any(|k| target_ok(k, s))
}
pub type Selected = BTreeMap<String, ComponentFile>;
pub fn select(
    m: &Manifest,
    b: &Bootstrap,
    game: &Game,
    preferences: &Graphics,
) -> Result<Selected> {
    let mut out = Selected::new();
    for comp in &m.components {
        if !comp.builds.contains(&game.build) {
            ensure!(
                comp.kind != "runtime",
                "Runtime не проверен для этой версии GMod."
            );
            continue;
        }
        match comp.kind.as_str() {
            "dxvk" if !preferences.dxvk || !b.dxvk => continue,
            "cef" if !preferences.cef || !b.cef => continue,
            "dxvk" => {
                ensure!(
                    comp.version.starts_with("3."),
                    "Политика видеодрайверов рассчитана на DXVK 3.x."
                );
                ensure!(
                    probe()?.iter().any(|g| g.supported),
                    "Обновите драйвер или выключите DXVK."
                );
            }
            "cef" => {
                for name in ["libcef.dll", "html_chromium.dll", "icudtl.dat"] {
                    ensure!(
                        comp.files.iter().any(
                            |f| f.target == format!("bin/win64/{name}") && f.original.is_some()
                        ),
                        "Нужен проверенный комплект CEF с привязкой к оригиналам."
                    );
                }
            }
            "runtime" => ensure!(comp.version == m.runtime, "Не совпадает версия Runtime."),
            _ => anyhow::bail!("Неизвестный компонент."),
        }
        for f in &comp.files {
            ensure!(
                target_ok(&comp.kind, &f.target),
                "Недопустимый путь компонента."
            );
            out.insert(f.target.clone(), f.clone());
        }
    }
    ensure!(
        out.contains_key("garrysmod/lua/bin/gmcl_grailwar_win64.dll"),
        "Runtime для этой сборки не опубликован."
    );
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_engine_override() {
        assert!(!target_ok("dxvk", "bin/win64/engine.dll"));
        assert!(!target_ok("cef", "bin/win64/locales/../x.pak"))
    }
    #[test]
    #[ignore = "reads actual Windows Vulkan devices"]
    fn local_vulkan() {
        println!("Vulkan: {:?}", probe())
    }
}
