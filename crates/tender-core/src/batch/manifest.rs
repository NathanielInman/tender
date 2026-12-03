//! Batch manifests: what to make and where to put it, checked before anything is bought.

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::guard::Purchase;
use crate::image_out::{check_out_path, normalize, read_ref};
use crate::models::{
    ImageModelSpec, estimate_cost_usd, resolve_model, validate_aspect_ratio, validate_image_size,
};
use crate::paths;

/// One manifest line. An unknown field is an error: ignoring a misspelled `refs` or `size`
/// buys the wrong image.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestItem {
    pub prompt: String,
    pub out: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(
        default,
        alias = "aspect_ratio",
        skip_serializing_if = "Option::is_none"
    )]
    pub aspect: Option<String>,
    #[serde(default, alias = "image_size", skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchItemSpec {
    pub key: String,
    pub prompt: String,
    pub out_path: PathBuf,
    pub aspect_ratio: String,
    pub image_size: String,
    pub refs: Vec<PathBuf>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Defaults<'a> {
    pub aspect: &'a str,
    pub size: &'a str,
    pub tag: Option<&'a str>,
}

fn resolve_path(raw: &Path, base_dir: &Path) -> PathBuf {
    if let Some(s) = raw.to_str()
        && (s == "~" || s.starts_with("~/"))
    {
        return paths::expand_tilde(s);
    }
    base_dir.join(raw)
}

pub fn parse_manifest(
    raw: &str,
    base_dir: &Path,
    defaults: Defaults<'_>,
) -> Result<Vec<BatchItemSpec>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("batch manifest is empty");
    }

    let manifest_items: Vec<ManifestItem> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).context("parsing JSON array batch manifest")?
    } else {
        let mut out = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let item: ManifestItem = serde_json::from_str(line)
                .with_context(|| format!("parsing JSONL manifest line {}", idx + 1))?;
            out.push(item);
        }
        out
    };
    if manifest_items.is_empty() {
        bail!("batch manifest contains no items");
    }

    let mut seen_keys = HashSet::new();
    let mut seen_outs = HashSet::new();
    let mut specs = Vec::with_capacity(manifest_items.len());
    for (idx, item) in manifest_items.into_iter().enumerate() {
        let n = idx + 1;
        if item.prompt.trim().is_empty() {
            bail!("manifest item {n} has an empty prompt");
        }
        if item.out.as_os_str().is_empty() {
            bail!("manifest item {n} has an empty out path");
        }
        let key = item
            .key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| format!("item-{idx:03}"));
        if !seen_keys.insert(key.clone()) {
            bail!("duplicate key `{key}` in batch manifest");
        }
        let out_path = resolve_path(&item.out, base_dir);
        if !seen_outs.insert(normalize(&out_path)?) {
            bail!(
                "manifest item {n} writes to {} like an earlier item: one image would replace the other",
                out_path.display()
            );
        }
        specs.push(BatchItemSpec {
            key,
            prompt: item.prompt,
            out_path,
            aspect_ratio: item.aspect.unwrap_or_else(|| defaults.aspect.to_string()),
            image_size: item.size.unwrap_or_else(|| defaults.size.to_string()),
            refs: item
                .refs
                .iter()
                .map(|p| resolve_path(p, base_dir))
                .collect(),
            tag: item.tag.or_else(|| defaults.tag.map(ToOwned::to_owned)),
        });
    }
    Ok(specs)
}

/// The manifest as resolved, so what was approved is exactly what gets submitted.
pub fn to_jsonl(items: &[BatchItemSpec]) -> Result<String> {
    let mut out = String::new();
    for it in items {
        out.push_str(&serde_json::to_string(&ManifestItem {
            prompt: it.prompt.clone(),
            out: it.out_path.clone(),
            key: Some(it.key.clone()),
            aspect: Some(it.aspect_ratio.clone()),
            size: Some(it.image_size.clone()),
            refs: it.refs.clone(),
            tag: it.tag.clone(),
        })?);
        out.push('\n');
    }
    Ok(out)
}

/// FNV-1a over the resolved manifest: recognizes a resubmit of the same work.
pub fn fingerprint(model: &str, items: &[BatchItemSpec]) -> Result<String> {
    let text = format!("{model}\n{}", to_jsonl(items)?);
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    Ok(format!("{hash:016x}"))
}

/// Everything about a batch that can be checked for free, and what it should cost.
pub fn validate(
    items: &[BatchItemSpec],
    model: &str,
    overwrite: bool,
    allow_paid: bool,
) -> Result<(&'static ImageModelSpec, Purchase)> {
    if items.is_empty() {
        bail!("batch manifest is empty");
    }
    let spec = resolve_model(model)?;
    let mut est_usd = 0.0f64;
    let mut max_item_usd = 0.0f64;
    for item in items {
        (|| -> Result<()> {
            validate_image_size(spec, &item.image_size)?;
            validate_aspect_ratio(&item.aspect_ratio)?;
            check_out_path(&item.out_path, overwrite)?;
            for r in &item.refs {
                read_ref(r)?;
            }
            Ok(())
        })()
        .with_context(|| format!("item `{}`", item.key))?;
        let est = estimate_item(spec, item);
        est_usd += est;
        max_item_usd = max_item_usd.max(est);
    }
    Ok((
        spec,
        Purchase {
            est_usd,
            max_item_usd,
            allow_paid,
        },
    ))
}

pub fn estimate_item(spec: &ImageModelSpec, item: &BatchItemSpec) -> f64 {
    estimate_cost_usd(spec, "batch", &item.image_size, item.refs.len())
}

/// What one image adds to an inline response, as base64.
pub fn response_bytes(size: &str) -> usize {
    const MIB: usize = 1024 * 1024;
    match size {
        "2K" => 8 * MIB,
        "4K" => 24 * MIB,
        _ => 3 * MIB,
    }
}

pub fn build_request(item: &BatchItemSpec) -> Result<Value> {
    let mut parts = vec![json!({ "text": item.prompt })];
    for r in &item.refs {
        let (raw, mime) = read_ref(r)?;
        parts.push(json!({
            "inlineData": {
                "mimeType": mime,
                "data": base64::engine::general_purpose::STANDARD.encode(&raw),
            }
        }));
    }
    Ok(json!({
        "contents": [{ "role": "user", "parts": parts }],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {
                "aspectRatio": item.aspect_ratio,
                "imageSize": item.image_size,
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_out::tiny_png;
    use crate::testing::TempDir;

    const D: Defaults<'_> = Defaults {
        aspect: "1:1",
        size: "1K",
        tag: None,
    };

    #[test]
    fn parses_jsonl_and_json_array_manifests_with_relative_paths() {
        let base = Path::new("/tmp/project/art");
        let jsonl = "\
# comment ignored
{\"prompt\":\"pixel sword\",\"out\":\"sprites/sword.png\"}
{\"key\":\"shield\",\"prompt\":\"wooden shield\",\"out\":\"/abs/shield.webp\",\"aspect\":\"4:3\",\"size\":\"2K\",\"tag\":\"gear\"}
";
        let d = Defaults {
            tag: Some("icons"),
            ..D
        };
        let items = parse_manifest(jsonl, base, d).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].key, "item-000");
        assert_eq!(
            items[0].out_path,
            Path::new("/tmp/project/art/sprites/sword.png")
        );
        assert_eq!(items[0].tag.as_deref(), Some("icons"));
        assert_eq!(items[1].key, "shield");
        assert_eq!(items[1].out_path, Path::new("/abs/shield.webp"));
        assert_eq!(items[1].aspect_ratio, "4:3");
        assert_eq!(items[1].tag.as_deref(), Some("gear"));

        // The resolved form reads back as the same batch.
        let again = parse_manifest(&to_jsonl(&items).unwrap(), Path::new("/"), D).unwrap();
        assert_eq!(again, items);
        assert_eq!(
            fingerprint("m", &again).unwrap(),
            fingerprint("m", &items).unwrap()
        );
        assert_ne!(
            fingerprint("m", &items).unwrap(),
            fingerprint("m", &items[..1]).unwrap()
        );

        let arr = parse_manifest(r#"[{"prompt":"coin","out":"coin.png"}]"#, base, D).unwrap();
        assert_eq!(arr[0].key, "item-000");
    }

    #[test]
    fn manifests_that_would_buy_the_wrong_thing_are_rejected() {
        let base = Path::new("/tmp/project/art");
        for (why, raw) in [
            ("empty", "  \n"),
            (
                "misspelled refs",
                r#"{"prompt":"x","out":"x.png","ref":["a.png"]}"#,
            ),
            (
                "per-item model",
                r#"{"prompt":"x","out":"x.png","model":"nb-pro"}"#,
            ),
            (
                "misspelled aspect",
                r#"{"prompt":"x","out":"x.png","aspct":"1:1"}"#,
            ),
            ("empty out", r#"{"prompt":"x","out":""}"#),
            ("empty prompt", r#"{"prompt":" ","out":"x.png"}"#),
            (
                "same key",
                "{\"key\":\"a\",\"prompt\":\"x\",\"out\":\"x.png\"}\n{\"key\":\"a\",\"prompt\":\"y\",\"out\":\"y.png\"}",
            ),
            (
                "same file",
                "{\"prompt\":\"x\",\"out\":\"x.png\"}\n{\"prompt\":\"y\",\"out\":\"./sub/../x.png\"}",
            ),
        ] {
            assert!(parse_manifest(raw, base, D).is_err(), "accepted: {why}");
        }
    }

    #[test]
    fn validation_prices_the_batch_and_checks_every_item() {
        let dir = TempDir::new("manifest");
        let item = BatchItemSpec {
            key: "a".into(),
            prompt: "x".into(),
            out_path: dir.path().join("a.png"),
            aspect_ratio: "1:1".into(),
            image_size: "1K".into(),
            refs: vec![],
            tag: None,
        };
        let (_, buy) = validate(&vec![item.clone(); 3], "nb2.1", false, true).unwrap();
        assert!((buy.est_usd - 0.060).abs() < 1e-9);
        for bad in [
            BatchItemSpec {
                aspect_ratio: "bogus".into(),
                ..item.clone()
            },
            BatchItemSpec {
                image_size: "9K".into(),
                ..item.clone()
            },
            BatchItemSpec {
                out_path: dir.path().to_path_buf(),
                ..item.clone()
            },
            BatchItemSpec {
                refs: vec![dir.path().join("none.png")],
                ..item.clone()
            },
        ] {
            assert!(validate(&[bad], "nb2.1", false, true).is_err());
        }
    }

    #[test]
    fn builds_generate_content_request_with_image_config() {
        let dir = TempDir::new("req");
        let ref_png = dir.path().join("ref.png");
        std::fs::write(&ref_png, tiny_png()).unwrap();
        let req = build_request(&BatchItemSpec {
            key: "k1".into(),
            prompt: "nordic lantern".into(),
            out_path: dir.path().join("out.png"),
            aspect_ratio: "16:9".into(),
            image_size: "2K".into(),
            refs: vec![ref_png],
            tag: None,
        })
        .unwrap();
        assert_eq!(req["contents"][0]["parts"][0]["text"], "nordic lantern");
        assert_eq!(
            req["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(req["generationConfig"]["responseModalities"][0], "IMAGE");
        assert_eq!(
            req["generationConfig"]["imageConfig"]["aspectRatio"],
            "16:9"
        );
        assert_eq!(req["generationConfig"]["imageConfig"]["imageSize"], "2K");
    }
}
