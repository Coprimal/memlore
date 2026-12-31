//! Language packs of the speech recognizer: what to download, from where, and
//! which pack serves a language.
//!
//! `catalog.json` is written by `scripts/gen-speech-catalog.mjs`; never edit it
//! by hand. Every URL carries the pinned revision, so an upstream re-upload
//! cannot change the bytes behind it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::Deserialize;

/// One gzip file of the model repository.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechAsset {
    /// Path in the repository, e.g. `models/vi.tzf.gz`.
    pub file: String,
    /// Size and lowercase hex SHA-256 of the gzip file.
    pub size: u64,
    pub sha256: String,
    /// Exact size after unpacking: the limit while unpacking.
    pub unpacked_size: u64,
}

impl SpeechAsset {
    pub fn url(&self) -> String {
        let SpeechCatalog { repo, revision, .. } = catalog();
        format!(
            "https://huggingface.co/{repo}/resolve/{revision}/{}",
            self.file
        )
    }

    /// Name of the unpacked file, e.g. `vi.tzf`.
    pub fn unpacked_name(&self) -> &str {
        let name = self.file.rsplit('/').next().unwrap_or(&self.file);
        name.strip_suffix(".gz").unwrap_or(name)
    }
}

/// A recognizer with the languages it knows.
#[derive(Debug, Deserialize)]
pub struct SpeechPack {
    pub id: String,
    #[serde(flatten)]
    pub asset: SpeechAsset,
    /// The model's own language codes, e.g. `vi`, `ar-EG`, `no-Bokmål`.
    pub languages: Vec<String>,
}

impl SpeechPack {
    fn has(&self, language: &str) -> bool {
        self.languages.iter().any(|l| l == language)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechCatalog {
    repo: String,
    /// Commit of the model repository; also the name of the download folder.
    pub revision: String,
    /// Needed next to every pack.
    pub voice_activity: SpeechAsset,
    /// Needed for paragraphs in file mode.
    pub paragraphs: SpeechAsset,
    /// Pack to download for a language that several packs have.
    preferred: BTreeMap<String, String>,
    pub packs: Vec<SpeechPack>,
}

impl SpeechCatalog {
    pub fn pack(&self, id: &str) -> Option<&SpeechPack> {
        self.packs.iter().find(|p| p.id == id)
    }

    /// Every language code once, sorted.
    pub fn languages(&self) -> BTreeSet<&str> {
        self.packs
            .iter()
            .flat_map(|p| p.languages.iter().map(String::as_str))
            .collect()
    }

    /// The pack that serves `language`: an installed one wins (the preferred one
    /// first, then catalog order), else the one to download. `None`: the
    /// catalog does not know the language.
    pub fn pack_for(
        &self,
        language: &str,
        installed: impl Fn(&SpeechPack) -> bool,
    ) -> Option<&SpeechPack> {
        let preferred = self.preferred.get(language).and_then(|id| self.pack(id));
        let mut having = preferred
            .into_iter()
            .chain(self.packs.iter().filter(|p| p.has(language)))
            .peekable();
        let to_download = having.peek().copied();
        having.find(|p| installed(p)).or(to_download)
    }
}

pub fn catalog() -> &'static SpeechCatalog {
    static CATALOG: OnceLock<SpeechCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("catalog.json"))
            .expect("catalog.json is generated and checked by the tests")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_can_download_every_language() {
        let catalog = catalog();
        let assets = catalog.packs.iter().map(|p| &p.asset);
        for asset in assets.chain([&catalog.voice_activity, &catalog.paragraphs]) {
            assert!(asset.size > 0 && asset.unpacked_size > 0, "{}", asset.file);
            assert!(asset.sha256.len() == 64 && asset.file.ends_with(".gz"));
            assert!(asset.url().contains(&catalog.revision));
        }
        for language in catalog.languages() {
            let pack = catalog.pack_for(language, |_| false).unwrap();
            assert!(pack.has(language), "{language} -> {}", pack.id);
        }
        assert!(catalog.pack_for("xx", |_| true).is_none());
    }

    #[test]
    fn an_installed_pack_wins_over_the_preferred_one() {
        let pick = |installed: &[&str]| {
            catalog()
                .pack_for("en", |p| installed.contains(&p.id.as_str()))
                .unwrap()
                .id
                .as_str()
        };
        assert_eq!(pick(&[]), "en-ru-uk");
        assert_eq!(pick(&["vi"]), "en-ru-uk");
        assert_eq!(pick(&["en-es-it-pt"]), "en-es-it-pt");
        assert_eq!(pick(&["en-es-it-pt", "en-ru-uk"]), "en-ru-uk");
    }
}
