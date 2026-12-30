//! Project-level texture dependency tracking (LM-020; DESIGN.md 9.1,
//! 11).
//!
//! DESIGN.md 9.1: "Track color space, texture paths, provenance, and
//! missing resources." LM-019 tracked texture references per material
//! revision ([`crate::material::TextureReference`]) and resolved them
//! safely per intent; this module closes the loop at **project scope**:
//! it walks every material revision persisted under `materials/` and
//! reports the complete set of image dependencies — with their color
//! spaces — together with every problem found (missing files, unsafe
//! paths, hash mismatches, invalid revision files).
//!
//! Dependency paths are project-relative by construction (the LM-019
//! resolver rules), so a project tree that is **relocated** as a whole
//! keeps resolving: resolution is always checked against the root the
//! caller passes, never against a stored absolute path.
//!
//! Like the per-intent resolver (DESIGN.md 8.1: fail clearly, or report
//! *all* problems), collection never stops at the first issue: one call
//! enumerates every dependency and every problem.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::id::{MaterialId, MaterialRevisionId};
use crate::material::{
    ImageDependencyIssue, ImageRole, MaterialRevisionRecord, TextureReference,
    resolve_texture_reference,
};
use crate::storage::{MATERIAL_REVISIONS_DIR, MATERIALS_DIR};

/// One image dependency recorded in a material revision.
///
/// The [`TextureReference`] carries the project-relative path, the
/// explicit color space and the optional SHA-256 checksum — the
/// provenance DESIGN.md 9.1 asks to track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTextureDependency {
    /// The material whose revision records this dependency.
    pub material_id: MaterialId,
    /// The specific revision that records it.
    pub revision_id: MaterialRevisionId,
    /// The role the image plays in the intent.
    pub role: ImageRole,
    /// The image reference as recorded (path, color space, checksum).
    pub reference: TextureReference,
}

/// A dependency that resolved safely against the project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProjectTexture {
    /// The dependency that was resolved.
    pub dependency: ProjectTextureDependency,
    /// The resolved absolute path (validated inside the project root
    /// by the LM-019 resolver rules).
    pub absolute_path: PathBuf,
}

/// One reason texture dependency collection is not clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectTextureIssue {
    /// A revision file could not be read, parsed, validated, or is
    /// inconsistent with its location (material id / revision id
    /// mismatch). The file is reported and the scan continues.
    InvalidRevision {
        /// The file (or directory) the problem was found in.
        path: String,
        /// Why the revision is not usable.
        reason: String,
    },
    /// An image reference inside an otherwise valid revision failed
    /// resolution (missing file, unsafe path, hash mismatch).
    Reference {
        /// The material whose revision records the reference.
        material_id: String,
        /// The revision that records the reference.
        revision_id: String,
        /// The underlying resolution issue.
        issue: ImageDependencyIssue,
    },
}

impl fmt::Display for ProjectTextureIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRevision { path, reason } => {
                write!(f, "material revision '{path}' is not usable: {reason}")
            }
            Self::Reference {
                material_id,
                revision_id,
                issue,
            } => {
                write!(
                    f,
                    "material '{material_id}' revision '{revision_id}': {issue}"
                )
            }
        }
    }
}

/// The outcome of scanning every material revision of a project: all
/// image dependencies found, the subset that resolved safely, and every
/// problem. The report is exhaustive — collection never stops at the
/// first issue (DESIGN.md 8.1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectTextureReport {
    /// Every image reference found, in deterministic order
    /// (material id, then revision file name, then role order).
    pub dependencies: Vec<ProjectTextureDependency>,
    /// The references that resolved safely (same order).
    pub resolved: Vec<ResolvedProjectTexture>,
    /// Every problem found, in scan order.
    pub issues: Vec<ProjectTextureIssue>,
}

impl ProjectTextureReport {
    /// Whether every dependency resolved without issues.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }

    /// All issues joined into one human-readable sentence (for
    /// structured error messages; mirrors
    /// [`crate::material::ImageDependencyReport::describe_issues`]).
    #[must_use]
    pub fn describe_issues(&self) -> String {
        self.issues
            .iter()
            .map(|issue| issue.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// Collects every image texture dependency recorded in the project's
/// material revisions, resolving each against `root`.
///
/// Scan rules:
///
/// 1. `materials/` is a lazily created directory (LM-019): when it is
///    absent the project has no material revisions and the report is
///    empty — not an error.
/// 2. Every `materials/<material_id>/revisions/*.json` file is parsed
///    and validated as a [`MaterialRevisionRecord`]; a file that cannot
///    be read, parsed, validated, or that contradicts its location
///    (material id or revision id mismatch) is reported as an
///    [`ProjectTextureIssue::InvalidRevision`] and the scan continues.
/// 3. Every image reference of a valid revision is resolved through
///    [`resolve_texture_reference`] (the LM-019 safety rules: lexical
///    project-relative paths, canonical containment, optional SHA-256);
///    failures become [`ProjectTextureIssue::Reference`] entries.
///
/// The function takes a plain root path (like the resolver) rather than
/// a [`crate::storage::ProjectStore`], so a relocated project tree can
/// be scanned without opening a store: relative references resolve
/// against whatever root is passed.
#[must_use]
pub fn collect_project_textures(root: &Path) -> ProjectTextureReport {
    let mut report = ProjectTextureReport::default();
    let materials_dir = root.join(MATERIALS_DIR);
    let material_entries = match fs::read_dir(&materials_dir) {
        Ok(entries) => entries,
        // No materials/ tree: the project simply has no material
        // revisions yet (the directory is created lazily, LM-019).
        Err(_) => return report,
    };

    let mut material_names: Vec<String> = material_entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    material_names.sort();

    for material_name in material_names {
        let material_dir = materials_dir.join(&material_name);
        let material_id = match MaterialId::new(material_name.clone()) {
            Ok(id) => id,
            Err(error) => {
                report.issues.push(ProjectTextureIssue::InvalidRevision {
                    path: material_dir.display().to_string(),
                    reason: format!("directory name is not a valid material id: {error}"),
                });
                continue;
            }
        };
        let revisions_dir = material_dir.join(MATERIAL_REVISIONS_DIR);
        let revision_entries = match fs::read_dir(&revisions_dir) {
            Ok(entries) => entries,
            // A material without a revisions/ tree yet: nothing to scan.
            Err(_) => continue,
        };

        let mut revision_paths: Vec<PathBuf> = revision_entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        revision_paths.sort();

        for revision_path in revision_paths {
            collect_revision_file(
                root,
                &material_id,
                &material_name,
                &revision_path,
                &mut report,
            );
        }
    }
    report
}

/// Scans one revision file into `report` (see [`collect_project_textures`]).
fn collect_revision_file(
    root: &Path,
    material_id: &MaterialId,
    material_name: &str,
    revision_path: &Path,
    report: &mut ProjectTextureReport,
) {
    let path_label = revision_path.display().to_string();
    if !revision_path.is_file() {
        return;
    }
    if revision_path.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return;
    }
    let bytes = match fs::read(revision_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            report.issues.push(ProjectTextureIssue::InvalidRevision {
                path: path_label,
                reason: format!("file could not be read: {error}"),
            });
            return;
        }
    };
    let record: MaterialRevisionRecord = match serde_json::from_slice(&bytes) {
        Ok(record) => record,
        Err(error) => {
            report.issues.push(ProjectTextureIssue::InvalidRevision {
                path: path_label,
                reason: format!("not a valid material revision document: {error}"),
            });
            return;
        }
    };
    if let Err(error) = record.validate() {
        report.issues.push(ProjectTextureIssue::InvalidRevision {
            path: path_label,
            reason: format!("revision does not validate: {error}"),
        });
        return;
    }
    if record.material_id != *material_id {
        report.issues.push(ProjectTextureIssue::InvalidRevision {
            path: path_label,
            reason: format!(
                "file content names material '{}' but the file is in material '{}'",
                record.material_id, material_name
            ),
        });
        return;
    }
    let stem = revision_path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if stem != record.revision_id.as_str() {
        report.issues.push(ProjectTextureIssue::InvalidRevision {
            path: path_label,
            reason: format!(
                "file name '{stem}' does not match revision id '{}'",
                record.revision_id
            ),
        });
        return;
    }

    for (role, reference) in record.intent.image_references() {
        let dependency = ProjectTextureDependency {
            material_id: material_id.clone(),
            revision_id: record.revision_id.clone(),
            role,
            reference: reference.clone(),
        };
        match resolve_texture_reference(root, reference) {
            Ok(absolute_path) => {
                report.dependencies.push(dependency.clone());
                report.resolved.push(ResolvedProjectTexture {
                    dependency,
                    absolute_path,
                });
            }
            Err(issue) => {
                report.dependencies.push(dependency);
                report.issues.push(ProjectTextureIssue::Reference {
                    material_id: material_id.to_string(),
                    revision_id: record.revision_id.to_string(),
                    issue,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ProjectId;
    use crate::material::{ColorSpace, MaterialIntent};
    use crate::storage::{ProjectStore, sha256_hex};

    /// A unique temporary directory removed on drop (LM-003 storage
    /// test pattern).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let mut path = std::env::temp_dir();
            path.push(format!(
                "lm020-texture-deps-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn project_id() -> ProjectId {
        ProjectId::new("lm020-project").unwrap()
    }

    /// Writes a tiny original fixture file (arbitrary bytes; the
    /// resolver only checks existence/path safety/checksums, the
    /// backend decodes real PNGs elsewhere).
    fn write_texture(root: &Path, relative: &str, contents: &[u8]) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).expect("create texture dir");
        fs::write(&path, contents).expect("write texture");
        path
    }

    fn reference(path: &str, color_space: ColorSpace, contents: Option<&[u8]>) -> TextureReference {
        let sha256 = contents.map(sha256_hex);
        TextureReference::try_new(path, color_space, sha256).unwrap()
    }

    fn init_store(root: &Path) -> ProjectStore {
        ProjectStore::init(root, project_id(), "Texture deps test").unwrap()
    }

    fn save_revision(
        store: &ProjectStore,
        material: &str,
        revision: &str,
        intent: &MaterialIntent,
    ) {
        let record = MaterialRevisionRecord::try_new(
            project_id(),
            MaterialId::new(material).unwrap(),
            MaterialRevisionId::new(revision).unwrap(),
            None,
            None,
            intent.clone(),
        )
        .unwrap();
        store.save_material_revision(&record).unwrap();
    }

    #[test]
    fn project_without_materials_tree_is_an_empty_report() {
        let tmp = TempDir::new("no-materials");
        let root = tmp.path().join("project");
        init_store(&root);
        // The materials/ directory is created lazily (LM-019): no tree,
        // no dependencies, and that is not an error.
        assert!(!root.join(MATERIALS_DIR).exists());
        let report = collect_project_textures(&root);
        assert!(report.is_clean());
        assert!(report.dependencies.is_empty());
        assert!(report.resolved.is_empty());
        assert!(report.issues.is_empty());
    }

    #[test]
    fn dependencies_and_color_spaces_are_tracked_per_revision() {
        let tmp = TempDir::new("tracked");
        let root = tmp.path().join("project");
        let store = init_store(&root);
        let albedo = write_texture(&root, "textures/albedo.png", b"albedo-bytes");
        let normal = write_texture(&root, "textures/normal.png", b"normal-bytes");

        let intent = MaterialIntent::try_new([0.5, 0.5, 0.5, 1.0], 0.5, 0.0)
            .unwrap()
            .with_base_color_image(reference(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(b"albedo-bytes"),
            ))
            .with_normal_image(reference(
                "textures/normal.png",
                ColorSpace::NonColor,
                Some(b"normal-bytes"),
            ));
        save_revision(&store, "paint", "rev-1", &intent);

        let report = collect_project_textures(&root);
        assert!(report.is_clean(), "{}", report.describe_issues());
        // Both roles are tracked, with their explicit color spaces.
        assert_eq!(report.dependencies.len(), 2);
        assert_eq!(report.resolved.len(), 2);
        let (role, reference) = (
            report.dependencies[0].role,
            &report.dependencies[0].reference,
        );
        assert_eq!(role, ImageRole::BaseColor);
        assert_eq!(reference.color_space, ColorSpace::Srgb);
        assert_eq!(reference.path, "textures/albedo.png");
        assert_eq!(report.dependencies[1].role, ImageRole::Normal);
        assert_eq!(
            report.dependencies[1].reference.color_space,
            ColorSpace::NonColor
        );
        // Material/revision provenance is carried on every dependency.
        assert_eq!(
            report.dependencies[0].material_id,
            MaterialId::new("paint").unwrap()
        );
        assert_eq!(
            report.dependencies[0].revision_id,
            MaterialRevisionId::new("rev-1").unwrap()
        );
        // Resolved paths are absolute and inside the project root.
        assert_eq!(report.resolved[0].absolute_path, albedo);
        assert_eq!(report.resolved[1].absolute_path, normal);
    }

    #[test]
    fn missing_and_mismatched_dependencies_are_all_reported() {
        let tmp = TempDir::new("issues");
        let root = tmp.path().join("project");
        let store = init_store(&root);
        // The roughness texture exists but its content does not match
        // the recorded checksum; the base-color file is absent.
        write_texture(&root, "textures/roughness.png", b"actual-content");

        let intent = MaterialIntent::try_new([0.5, 0.5, 0.5, 1.0], 0.5, 0.0)
            .unwrap()
            .with_base_color_image(reference(
                "textures/missing-albedo.png",
                ColorSpace::Srgb,
                None,
            ))
            .with_roughness_image(reference(
                "textures/roughness.png",
                ColorSpace::NonColor,
                Some(b"recorded-content"),
            ));
        save_revision(&store, "paint", "rev-1", &intent);

        let report = collect_project_textures(&root);
        // The report is exhaustive: both problems in one report, and
        // both dependencies are still tracked.
        assert_eq!(report.issues.len(), 2, "{}", report.describe_issues());
        assert_eq!(report.resolved.len(), 0);
        assert_eq!(report.dependencies.len(), 2);
        let text = report.describe_issues();
        assert!(text.contains("does not exist"), "{text}");
        assert!(text.contains("checksum mismatch"), "{text}");
        assert!(text.contains("paint"), "{text}");
        assert!(text.contains("rev-1"), "{text}");
    }

    #[test]
    fn relocated_project_resolves_relative_texture_paths() {
        // LM-020 acceptance: relocated project fixtures resolve
        // relative texture paths. The whole project tree moves; the
        // references are project-relative, so they resolve unchanged
        // against the new root.
        let tmp = TempDir::new("relocate");
        let original = tmp.path().join("project");
        let store = init_store(&original);
        write_texture(&original, "textures/albedo.png", b"relocated-bytes");
        let intent = MaterialIntent::try_new([0.5, 0.5, 0.5, 1.0], 0.5, 0.0)
            .unwrap()
            .with_base_color_image(reference(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(b"relocated-bytes"),
            ));
        save_revision(&store, "paint", "rev-1", &intent);

        let report = collect_project_textures(&original);
        assert!(report.is_clean(), "{}", report.describe_issues());
        assert_eq!(report.resolved.len(), 1);

        // Move the entire project tree to a new location (same parent
        // directory, so a plain rename is valid).
        let relocated = tmp.path().join("moved-project");
        fs::rename(&original, &relocated).expect("relocate project tree");
        assert!(!original.exists());

        let report = collect_project_textures(&relocated);
        assert!(
            report.is_clean(),
            "relocated project must resolve relative paths: {}",
            report.describe_issues()
        );
        assert_eq!(report.resolved.len(), 1);
        assert_eq!(
            report.resolved[0].absolute_path,
            relocated.join("textures/albedo.png")
        );
        assert_eq!(report.dependencies[0].reference.path, "textures/albedo.png");
    }

    #[test]
    fn invalid_revision_files_are_reported_and_scanning_continues() {
        let tmp = TempDir::new("invalid");
        let root = tmp.path().join("project");
        let store = init_store(&root);
        write_texture(&root, "textures/albedo.png", b"valid-bytes");
        let intent = MaterialIntent::try_new([0.5, 0.5, 0.5, 1.0], 0.5, 0.0)
            .unwrap()
            .with_base_color_image(reference(
                "textures/albedo.png",
                ColorSpace::Srgb,
                Some(b"valid-bytes"),
            ));
        save_revision(&store, "paint", "rev-1", &intent);

        let revisions = root
            .join(MATERIALS_DIR)
            .join("paint")
            .join(MATERIAL_REVISIONS_DIR);
        // A corrupt document and a misnamed file (stem does not match
        // any revision id) must be reported, not crash the scan.
        fs::write(revisions.join("broken.json"), b"{ not json").unwrap();
        fs::write(revisions.join("rev-1.copy.json"), b"{}").unwrap();

        let report = collect_project_textures(&root);
        // The valid revision is still collected...
        assert_eq!(report.resolved.len(), 1);
        // ...and both bad files are reported.
        assert_eq!(report.issues.len(), 2, "{}", report.describe_issues());
        let text = report.describe_issues();
        assert!(text.contains("broken.json"), "{text}");
        assert!(text.contains("rev-1.copy.json"), "{text}");
        assert!(
            report
                .issues
                .iter()
                .all(|issue| matches!(issue, ProjectTextureIssue::InvalidRevision { .. }))
        );
    }

    #[test]
    fn revision_naming_conflicts_are_reported() {
        // A revision document whose material id contradicts its
        // directory is reported (mirrors the storage integrity rules,
        // but as a scan issue instead of a hard error).
        let tmp = TempDir::new("mismatch");
        let root = tmp.path().join("project");
        let store = init_store(&root);
        let intent = MaterialIntent::try_new([0.5, 0.5, 0.5, 1.0], 0.5, 0.0).unwrap();
        save_revision(&store, "paint", "rev-1", &intent);
        // Overwrite with a record naming a different material, under a
        // matching file name... the content/directory conflict is caught.
        let foreign = MaterialRevisionRecord::try_new(
            project_id(),
            MaterialId::new("other").unwrap(),
            MaterialRevisionId::new("rev-1").unwrap(),
            None,
            None,
            intent,
        )
        .unwrap();
        let path = root
            .join(MATERIALS_DIR)
            .join("paint")
            .join(MATERIAL_REVISIONS_DIR)
            .join("rev-1.json");
        fs::write(&path, serde_json::to_vec_pretty(&foreign).unwrap()).unwrap();

        let report = collect_project_textures(&root);
        assert!(report.dependencies.is_empty());
        assert_eq!(report.issues.len(), 1);
        match &report.issues[0] {
            ProjectTextureIssue::InvalidRevision { reason, .. } => {
                assert!(reason.contains("names material 'other'"), "{reason}");
            }
            other => panic!("expected InvalidRevision, got {other:?}"),
        }
    }
}
