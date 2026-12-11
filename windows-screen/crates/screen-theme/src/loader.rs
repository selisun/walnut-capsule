//! 主题加载与校验。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use screen_core::{OverlayShape, OverlaySlot, ResourceKind, ShapeKind, ThemeConfig};

use crate::error::ThemeError;

pub const MAX_THEME_BYTES: usize = 2 * 1024 * 1024;
const MAX_TEXT_FIELD: usize = 64;
const MAX_PATH_LEN: usize = 200;
/// 背景图最多几个品牌变体：cpu（amd/intel/unknown）× gpu（nvidia/amd/intel/unknown）
/// = 12 种组合，每种再分横竖两套图，共 24 个。
const MAX_BG_VARIANTS: usize = 24;

const PALETTE_KEYS: [&str; 7] = ["bg", "card", "text", "dim", "accent", "warn", "danger"];
const TEMPLATE_NAMES: [&str; 5] = [
    "portrait-2col",
    "landscape-4col",
    "wide-6col",
    "square-2x2",
    "generic-4col",
];

/// 从字符串加载并校验主题。
pub fn load_str(json: &str) -> Result<ThemeConfig, ThemeError> {
    if json.len() > MAX_THEME_BYTES {
        return Err(ThemeError::TooLarge {
            max: MAX_THEME_BYTES,
            got: json.len(),
        });
    }
    let theme: ThemeConfig =
        serde_json::from_str(json).map_err(|e| ThemeError::Parse(e.to_string()))?;
    validate(&theme)?;
    Ok(theme)
}

/// 扫描目录下全部 `*.json` 主题（按文件名排序，忽略子目录与其他扩展名）。
///
/// 目录不存在或不可读时返回空列表、无错误：用户主题是可选增强，不能因此阻断启动。
/// 单个文件失败只影响该文件，错误连同路径返回给调用方记录。
pub fn load_dir(dir: &Path) -> (Vec<ThemeConfig>, Vec<(PathBuf, ThemeError)>) {
    let mut loaded = Vec::new();
    let mut errors = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (loaded, errors);
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    files.sort();
    for path in files {
        match std::fs::read_to_string(&path) {
            Ok(text) => match load_str(&text) {
                Ok(theme) => loaded.push(theme),
                Err(err) => errors.push((path, err)),
            },
            Err(err) => errors.push((path, ThemeError::Parse(err.to_string()))),
        }
    }
    (loaded, errors)
}

pub fn validate(theme: &ThemeConfig) -> Result<(), ThemeError> {
    if theme.schema != ThemeConfig::SCHEMA_V1 {
        return Err(ThemeError::UnsupportedSchema(theme.schema.clone()));
    }
    if theme.id.trim().is_empty() || theme.id.len() > MAX_TEXT_FIELD {
        return Err(ThemeError::InvalidField("id".to_string()));
    }
    if !theme
        .id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ThemeError::InvalidField("id 字符集".to_string()));
    }
    if theme.name.trim().is_empty() {
        return Err(ThemeError::InvalidField("name".to_string()));
    }
    if !valid_semver(&theme.version) {
        return Err(ThemeError::VersionMismatch(theme.version.clone()));
    }

    let typo = &theme.typography;
    if typo.family.trim().is_empty() || typo.family.len() > MAX_TEXT_FIELD {
        return Err(ThemeError::InvalidField("typography.family".to_string()));
    }
    if !typo.base_px.is_finite() || !(6.0..=48.0).contains(&typo.base_px) {
        return Err(ThemeError::InvalidField("typography.base_px".to_string()));
    }
    if !typo.scale.is_finite() || !(0.5..=3.0).contains(&typo.scale) {
        return Err(ThemeError::InvalidField("typography.scale".to_string()));
    }
    for (key, weight) in &typo.weights {
        if !(100..=900).contains(weight) || !key.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(ThemeError::InvalidField("typography.weights".to_string()));
        }
    }

    let bg = &theme.background;
    if !bg.dim.is_finite() || !(0.0..=1.0).contains(&bg.dim) {
        return Err(ThemeError::InvalidField("background.dim".to_string()));
    }
    if let Some(path) = &bg.image {
        validate_path(path)?;
        let found = theme
            .resources
            .iter()
            .any(|r| r.kind == ResourceKind::Image && r.path == *path);
        if !found {
            return Err(ThemeError::MissingResource(path.clone()));
        }
    }
    if bg.variants.len() > MAX_BG_VARIANTS {
        return Err(ThemeError::InvalidField("background.variants".to_string()));
    }
    for (key, path) in &bg.variants {
        if !valid_variant_key(key) {
            return Err(ThemeError::InvalidField(format!(
                "background.variants 键名：{key}"
            )));
        }
        validate_path(path)?;
        let found = theme
            .resources
            .iter()
            .any(|r| r.kind == ResourceKind::Image && r.path == *path);
        if !found {
            return Err(ThemeError::MissingResource(path.clone()));
        }
    }

    let mut seen = HashSet::new();
    for kind in &theme.components.visible {
        if !seen.insert(*kind) {
            return Err(ThemeError::InvalidField(format!(
                "components.visible 重复：{}",
                kind.as_str()
            )));
        }
    }
    if theme.components.visible.is_empty() {
        return Err(ThemeError::InvalidField("components.visible".to_string()));
    }
    for (name, style) in &theme.components.styles {
        if !theme.components.visible.iter().any(|k| k.as_str() == name) {
            return Err(ThemeError::InvalidField(format!(
                "components.styles 引用了未显示组件：{name}"
            )));
        }
        if let Some(accent) = &style.accent {
            if !PALETTE_KEYS.contains(&accent.as_str()) {
                return Err(ThemeError::InvalidField(format!(
                    "components.styles.{name}.accent"
                )));
            }
        }
    }

    let mut paths = HashSet::new();
    for resource in &theme.resources {
        validate_path(&resource.path)?;
        if !paths.insert(resource.path.clone()) {
            return Err(ThemeError::InvalidField(format!(
                "资源路径重复：{}",
                resource.path
            )));
        }
        validate_extension(resource)?;
        match &resource.sha256 {
            Some(hash) if is_sha256(hash) => {}
            _ => return Err(ThemeError::MissingHash(resource.path.clone())),
        }
    }

    if theme.layout.template != "auto" && !TEMPLATE_NAMES.contains(&theme.layout.template.as_str())
    {
        return Err(ThemeError::InvalidField("layout.template".to_string()));
    }
    if let Some(render) = &theme.render {
        if !["legacy-single", "legacy-dual", "legacy-overlay"].contains(&render.as_str()) {
            return Err(ThemeError::InvalidField("render".to_string()));
        }
    }
    if let Some(overlay) = &theme.overlay {
        validate_slots(&overlay.slots, "overlay.slots")?;
        for (orientation, slots) in &overlay.variants {
            if !matches!(orientation.as_str(), "landscape" | "portrait") {
                return Err(ThemeError::InvalidField(format!(
                    "overlay.variants 键名：{orientation}"
                )));
            }
            validate_slots(slots, "overlay.variants")?;
        }
        validate_shapes(&overlay.shapes, "overlay.shapes")?;
        for (orientation, shapes) in &overlay.shape_variants {
            if !matches!(orientation.as_str(), "landscape" | "portrait") {
                return Err(ThemeError::InvalidField(format!(
                    "overlay.shape_variants 键名：{orientation}"
                )));
            }
            validate_shapes(shapes, "overlay.shape_variants")?;
        }
        if overlay.slots.is_empty()
            && overlay.variants.is_empty()
            && overlay.shapes.is_empty()
            && overlay.shape_variants.is_empty()
        {
            return Err(ThemeError::InvalidField("overlay".to_string()));
        }
    }
    for (profile, template) in &theme.layout.overrides {
        if profile.trim().is_empty() {
            return Err(ThemeError::InvalidField("layout.overrides 键".to_string()));
        }
        if !TEMPLATE_NAMES.contains(&template.as_str()) {
            return Err(ThemeError::InvalidField(format!(
                "layout.overrides[{profile}]"
            )));
        }
    }

    Ok(())
}

fn valid_semver(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
}

/// 数值槽位校验：数量、坐标与字号。
fn validate_slots(slots: &[OverlaySlot], field: &str) -> Result<(), ThemeError> {
    if slots.len() > 64 {
        return Err(ThemeError::InvalidField(format!("{field} 数量")));
    }
    for slot in slots {
        let inside = (0.0..=1024.0).contains(&slot.x)
            && (0.0..=1024.0).contains(&slot.y)
            && (0.0..=1024.0).contains(&slot.w)
            && slot.x + slot.w <= 1024.0;
        if !inside || !(6.0..=96.0).contains(&slot.size) {
            return Err(ThemeError::InvalidField(format!(
                "{field}[{:?}]",
                slot.metric
            )));
        }
    }
    Ok(())
}

/// 图形槽位校验：数量与几何参数必须合法，避免把设备画糊。
fn validate_shapes(shapes: &[OverlayShape], field: &str) -> Result<(), ThemeError> {
    if shapes.len() > 32 {
        return Err(ThemeError::InvalidField(format!("{field} 数量")));
    }
    for shape in shapes {
        let ok = match shape.kind {
            ShapeKind::Ring => {
                shape.radius > 0.0
                    && shape.thickness > 0.0
                    && shape.thickness < shape.radius
                    && shape.sweep_deg > 0.0
                    && shape.sweep_deg <= 360.0
                    && (0.0..=1024.0).contains(&shape.cx)
                    && (0.0..=1024.0).contains(&shape.cy)
            }
            ShapeKind::Bar => {
                shape.w > 0.0
                    && shape.h > 0.0
                    && (0.0..=1024.0).contains(&shape.x)
                    && (0.0..=1024.0).contains(&shape.y)
                    && shape.x + shape.w <= 1024.0
            }
        };
        if !ok {
            return Err(ThemeError::InvalidField(format!(
                "{field}[{:?}]",
                shape.metric
            )));
        }
    }
    Ok(())
}

/// 背景变体键名：`{cpu}-{gpu}`，或带方向前缀的 `landscape-{cpu}-{gpu}` / `portrait-{cpu}-{gpu}`。
fn valid_variant_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('-').collect();
    let (cpu, gpu) = match parts.as_slice() {
        // ARM 平台没有 CPU/GPU 厂商之分，底图键固定为 `arm`（可带方向前缀）。
        ["arm"] => return true,
        ["landscape" | "portrait", "arm"] => return true,
        [cpu, gpu] => (*cpu, *gpu),
        ["landscape" | "portrait", cpu, gpu] => (*cpu, *gpu),
        _ => return false,
    };
    matches!(cpu, "amd" | "intel" | "unknown")
        && matches!(gpu, "nvidia" | "amd" | "intel" | "unknown")
}

pub fn is_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())
}

fn validate_path(path: &str) -> Result<(), ThemeError> {
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(ThemeError::UnsafePath(path.to_string()));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.contains(':') {
        return Err(ThemeError::UnsafePath(path.to_string()));
    }
    if path.contains('\\') {
        return Err(ThemeError::UnsafePath(path.to_string()));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('\0'))
    {
        return Err(ThemeError::UnsafePath(path.to_string()));
    }
    Ok(())
}

fn validate_extension(resource: &screen_core::ResourceRef) -> Result<(), ThemeError> {
    let ext = resource
        .path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let forbidden = [
        "ps1", "exe", "dll", "bat", "cmd", "js", "vbs", "scr", "msi", "com", "cpl", "jar",
    ];
    if forbidden.contains(&ext.as_str()) {
        return Err(ThemeError::ForbiddenResource(resource.path.clone()));
    }
    let allowed = match resource.kind {
        ResourceKind::Image => ["png", "jpg", "jpeg", "bmp"].as_slice(),
        ResourceKind::Font => ["ttf", "otf", "woff2"].as_slice(),
    };
    if !allowed.contains(&ext.as_str()) {
        return Err(ThemeError::ForbiddenResource(resource.path.clone()));
    }
    Ok(())
}

/// 内置组件占位，供未来默认主题扩展时复用。
pub fn default_visible_components() -> Vec<screen_core::ComponentKind> {
    screen_core::Components::default().visible
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r##"{
        "schema":"hetao.theme/1",
        "id":"test",
        "name":"测试主题",
        "version":"1.0.0",
        "palette":{
            "bg":"#101418","card":"#1B2028","text":"#E8EDF2",
            "dim":"#8A94A6","accent":"#37D67A","warn":"#FFB020","danger":"#FF5A5F"
        }
    }"##;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn with_resource(path: &str, kind: &str, hash: Option<&str>) -> String {
        let hash_field = match hash {
            Some(h) => format!(r#","sha256":"{h}""#),
            None => String::new(),
        };
        format!(
            r##"{{
                "schema":"hetao.theme/1","id":"res","name":"资源主题","version":"1.0.0",
                "palette":{{"bg":"#101418","card":"#1B2028","text":"#E8EDF2","dim":"#8A94A6","accent":"#37D67A","warn":"#FFB020","danger":"#FF5A5F"}},
                "background":{{"image":"{path}"}},
                "resources":[{{"path":"{path}","kind":"{kind}"{hash_field}}}]
            }}"##
        )
    }

    fn with_variants(key: &str, path: &str, include_resource: bool) -> String {
        let extra = if include_resource {
            format!(r#",{{"path":"{path}","kind":"image","sha256":"{HASH}"}}"#)
        } else {
            String::new()
        };
        format!(
            r##"{{
                "schema":"hetao.theme/1","id":"var","name":"变体主题","version":"1.0.0",
                "palette":{{"bg":"#101418","card":"#1B2028","text":"#E8EDF2","dim":"#8A94A6","accent":"#37D67A","warn":"#FFB020","danger":"#FF5A5F"}},
                "background":{{"image":"base.png","variants":{{"{key}":"{path}"}}}},
                "resources":[{{"path":"base.png","kind":"image","sha256":"{HASH}"}}{extra}]
            }}"##
        )
    }

    #[test]
    fn brand_variant_is_accepted() {
        let theme = load_str(&with_variants("intel-nvidia", "pc-intel-nvidia.png", true))
            .expect("合法变体应通过校验");
        assert_eq!(
            theme
                .background
                .variants
                .get("intel-nvidia")
                .map(String::as_str),
            Some("pc-intel-nvidia.png")
        );
    }

    #[test]
    fn arm_variant_key_is_accepted() {
        // ARM 平台底图键：`arm` / `landscape-arm` / `portrait-arm`
        for key in ["arm", "landscape-arm", "portrait-arm"] {
            let theme =
                load_str(&with_variants(key, "pc-arm.png", true)).expect("ARM 变体键应通过校验");
            assert_eq!(
                theme.background.variants.get(key).map(String::as_str),
                Some("pc-arm.png")
            );
        }
    }

    #[test]
    fn arm_variant_key_rejects_extra_parts() {
        for key in ["landscape-arm-amd", "arm-nvidia", "desktop-arm"] {
            assert!(
                matches!(
                    load_str(&with_variants(key, "pc.png", true)),
                    Err(ThemeError::InvalidField(_))
                ),
                "非法键名应被拒绝：{key}"
            );
        }
    }

    #[test]
    fn variant_key_must_be_lowercase_pair() {
        for key in ["Intel-NVIDIA", "amd", "amd-nvidia-intel", "amd-gpu", ""] {
            let bad = with_variants(key, "pc.png", true);
            assert!(
                matches!(load_str(&bad), Err(ThemeError::InvalidField(_))),
                "非法键名应被拒绝：{key}"
            );
        }
    }

    #[test]
    fn variant_image_must_be_declared_in_resources() {
        let bad = with_variants("amd-amd", "missing.png", false);
        assert!(matches!(
            load_str(&bad),
            Err(ThemeError::MissingResource(_))
        ));
    }

    #[test]
    fn orientation_specific_brand_matrix_is_accepted() {
        // 官方皮肤：5 种品牌组合 × 横竖两套底图 = 10 个变体，不能被数量上限误判
        let combos = [
            "amd-amd",
            "amd-nvidia",
            "intel-amd",
            "intel-nvidia",
            "intel-intel",
        ];
        let mut variants = Vec::new();
        let mut resources = vec![format!(
            r#"{{"path":"base.png","kind":"image","sha256":"{HASH}"}}"#
        )];
        for combo in combos {
            for (orientation, tag) in [("landscape", "l"), ("portrait", "p")] {
                let path = format!("pc-{tag}-{combo}.png");
                variants.push(format!(r#""{orientation}-{combo}":"{path}""#));
                resources.push(format!(
                    r#"{{"path":"{path}","kind":"image","sha256":"{HASH}"}}"#
                ));
            }
        }
        let json = format!(
            r##"{{
                "schema":"hetao.theme/1","id":"matrix","name":"品牌矩阵","version":"1.0.0",
                "palette":{{"bg":"#101418","card":"#1B2028","text":"#E8EDF2","dim":"#8A94A6","accent":"#37D67A","warn":"#FFB020","danger":"#FF5A5F"}},
                "background":{{"image":"base.png","variants":{{{}}}}},
                "resources":[{}]
            }}"##,
            variants.join(","),
            resources.join(",")
        );
        let theme = load_str(&json).expect("10 个品牌变体应通过校验");
        assert_eq!(theme.background.variants.len(), 10);
    }

    #[test]
    fn minimal_theme_is_valid() {
        let theme = load_str(BASE).expect("theme");
        assert_eq!(theme.id, "test");
        assert_eq!(theme.components.visible.len(), 5);
    }

    #[test]
    fn unknown_top_level_field_is_rejected() {
        let bad = BASE.replace("{", "{\"extra\":1,");
        assert!(matches!(load_str(&bad), Err(ThemeError::Parse(_))));
    }

    #[test]
    fn unsupported_schema_is_rejected() {
        let bad = BASE.replace("hetao.theme/1", "hetao.theme/2");
        assert!(matches!(
            load_str(&bad),
            Err(ThemeError::UnsupportedSchema(_))
        ));
    }

    #[test]
    fn invalid_color_is_rejected_at_parse() {
        let bad = BASE.replace("#101418", "red");
        assert!(matches!(load_str(&bad), Err(ThemeError::Parse(_))));
    }

    #[test]
    fn absolute_and_traversal_paths_are_rejected() {
        let bad = with_resource("/etc/passwd", "image", Some(HASH));
        assert!(matches!(load_str(&bad), Err(ThemeError::UnsafePath(_))));
        let bad = with_resource("../secret.png", "image", Some(HASH));
        assert!(matches!(load_str(&bad), Err(ThemeError::UnsafePath(_))));
        let bad = with_resource("C:/tmp/x.png", "image", Some(HASH));
        assert!(matches!(load_str(&bad), Err(ThemeError::UnsafePath(_))));
    }

    #[test]
    fn script_resources_are_forbidden() {
        let bad = with_resource("assets/theme.ps1", "image", Some(HASH));
        assert!(matches!(
            load_str(&bad),
            Err(ThemeError::ForbiddenResource(_))
        ));
    }

    #[test]
    fn image_extension_is_enforced() {
        let bad = with_resource("assets/bg.svg", "image", Some(HASH));
        assert!(matches!(
            load_str(&bad),
            Err(ThemeError::ForbiddenResource(_))
        ));
    }

    #[test]
    fn missing_hash_is_rejected() {
        let bad = with_resource("assets/bg.png", "image", None);
        assert!(matches!(load_str(&bad), Err(ThemeError::MissingHash(_))));
    }

    #[test]
    fn background_not_registered_is_rejected() {
        let json = BASE.replace(
            "\"palette\"",
            "\"background\":{\"image\":\"assets/bg.png\"},\"resources\":[],\"palette\"",
        );
        assert!(matches!(
            load_str(&json),
            Err(ThemeError::MissingResource(_))
        ));
    }

    #[test]
    fn duplicate_visible_component_is_rejected() {
        let json = BASE.replace(
            "\"palette\"",
            "\"components\":{\"visible\":[\"cpu\",\"cpu\"]},\"palette\"",
        );
        assert!(matches!(load_str(&json), Err(ThemeError::InvalidField(_))));
    }

    #[test]
    fn unknown_template_is_rejected() {
        let json = BASE.replace(
            "\"palette\"",
            "\"layout\":{\"template\":\"made-up\"},\"palette\"",
        );
        assert!(matches!(load_str(&json), Err(ThemeError::InvalidField(_))));
    }

    #[test]
    fn valid_resource_theme_loads() {
        let good = with_resource("assets/bg.png", "image", Some(HASH));
        let theme = load_str(&good).expect("theme");
        assert_eq!(theme.resources.len(), 1);
        assert_eq!(theme.background.image.as_deref(), Some("assets/bg.png"));
    }

    #[test]
    fn default_visible_components_are_non_empty() {
        assert_eq!(default_visible_components().len(), 5);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hetao-theme-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn load_dir_reads_json_and_reports_bad_files() {
        let dir = temp_dir("dir");
        std::fs::write(dir.join("a.json"), BASE).expect("write a");
        std::fs::write(dir.join("b.json"), BASE.replace("\"test\"", "\"test2\"")).expect("write b");
        std::fs::write(dir.join("bad.json"), "{not json").expect("write bad");
        std::fs::write(dir.join("note.txt"), BASE).expect("write txt");

        let (loaded, errors) = load_dir(&dir);
        assert_eq!(loaded.len(), 2, "只加载合法 json");
        assert_eq!(errors.len(), 1, "坏文件只影响自身");
        assert_eq!(loaded[0].id, "test", "按文件名排序");
        assert_eq!(loaded[1].id, "test2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_dir_missing_directory_is_not_an_error() {
        let dir = std::env::temp_dir().join("hetao-theme-definitely-missing");
        let (loaded, errors) = load_dir(&dir);
        assert!(loaded.is_empty());
        assert!(errors.is_empty());
    }
}
