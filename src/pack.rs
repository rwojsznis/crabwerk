use std::{
    collections::{HashMap, HashSet},
    fs::File,
    hash::Hasher,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::Context;
use core::hash::Hash;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::{
    PackageTodo, checker::ViolationIdentifier, file_utils::expand_glob, ignored,
};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Clone)]
pub struct Pack {
    #[serde(skip)]
    pub yml: PathBuf,

    #[serde(skip)]
    pub name: String,

    #[serde(skip)]
    pub relative_path: PathBuf,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_dependencies: Option<CheckerSetting>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_privacy: Option<CheckerSetting>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_visibility: Option<CheckerSetting>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_layers: Option<CheckerSetting>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,

    #[serde(
        default,
        skip_serializing_if = "HashSet::is_empty",
        serialize_with = "serialize_sorted_hashset_of_strings"
    )]
    pub dependencies: HashSet<String>,

    #[serde(
        default,
        skip_serializing_if = "HashSet::is_empty",
        serialize_with = "serialize_sorted_hashset_of_strings"
    )]
    pub ignored_dependencies: HashSet<String>,

    #[serde(
        default,
        skip_serializing_if = "HashSet::is_empty",
        serialize_with = "serialize_sorted_hashset_of_strings"
    )]
    pub ignored_private_constants: HashSet<String>,

    #[serde(
        default,
        skip_serializing_if = "HashSet::is_empty",
        serialize_with = "serialize_sorted_hashset_of_strings"
    )]
    pub private_constants: HashSet<String>,

    #[serde(skip)]
    pub package_todo: PackageTodo,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_sorted_option_hashset_of_strings"
    )]
    pub visible_to: Option<HashSet<String>>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_folder_privacy: Option<CheckerSetting>,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_checker_setting",
        deserialize_with = "deserialize_checker_setting"
    )]
    pub enforce_folder_visibility: Option<CheckerSetting>, // deprecated

    #[serde(skip_serializing_if = "is_default_public_path")]
    pub public_path: Option<PathBuf>,

    #[serde(flatten)]
    pub client_keys: HashMap<String, Value>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement_globs_ignore: Option<Vec<EnforcementGlobsIgnore>>,
}

impl Hash for Pack {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize, Clone)]
pub struct EnforcementGlobsIgnore {
    #[serde(
        default,
        serialize_with = "serialize_sorted_hashset_of_strings",
        skip_serializing_if = "HashSet::is_empty"
    )]
    pub enforcements: HashSet<String>,

    #[serde(
        default,
        deserialize_with = "deserialize_globs",
        serialize_with = "serialize_sorted_hashset_of_strings",
        skip_serializing_if = "HashSet::is_empty"
    )]
    pub ignores: HashSet<String>,

    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize, Clone)]
pub enum CheckerSetting {
    #[default]
    False,
    True,
    Strict,
}

impl CheckerSetting {
    pub const fn is_false(&self) -> bool {
        matches!(self, Self::False)
    }

    pub const fn is_strict(&self) -> bool {
        matches!(self, Self::Strict)
    }
}

impl Pack {
    pub fn last_name(&self) -> &str {
        self.name.split('/').next_back().unwrap()
    }

    pub fn all_violations(&self) -> Vec<ViolationIdentifier> {
        let mut violations = Vec::new();
        let violations_by_pack = &self.package_todo.violations_by_defining_pack;
        for (defining_pack_name, violation_groups) in violations_by_pack {
            for (constant_name, violation_group) in violation_groups {
                for violation_type in &violation_group.violation_types {
                    for file in &violation_group.files {
                        let identifier = ViolationIdentifier {
                            violation_type: violation_type.clone(),
                            strict: false,
                            file: file.clone(),
                            constant_name: constant_name.clone(),
                            referencing_pack_name: self.name.clone(),
                            defining_pack_name: defining_pack_name.clone(),
                        };

                        violations.push(identifier);
                    }
                }
            }
        }
        violations
    }

    pub fn from_path(
        package_yml_absolute_path: &Path,
        absolute_root: &Path,
    ) -> anyhow::Result<Self> {
        let mut yaml_contents = String::new();

        let mut file = File::open(package_yml_absolute_path).map_err(|e| {
            anyhow::Error::new(e).context(format!(
                "Failed to open the YAML file at {:?}",
                package_yml_absolute_path
            ))
        })?;

        file.read_to_string(&mut yaml_contents).map_err(|e| {
            anyhow::Error::new(e).context(format!(
                "Failed to read the YAML file at {:?}",
                package_yml_absolute_path
            ))
        })?;

        let absolute_path_to_package_todo = package_yml_absolute_path
            .parent()
            .unwrap()
            .join("package_todo.yml");

        let package_todo: PackageTodo = if absolute_path_to_package_todo
            .exists()
        {
            let mut package_todo_contents = String::new();
            let mut file = File::open(&absolute_path_to_package_todo)
                .context("Failed to open the package_todo.yml file")?;
            file.read_to_string(&mut package_todo_contents)
                .context("Could not read the package_todo.yml file")?;
            crate::yaml::from_str(&package_todo_contents).with_context(|| {
                format!(
                    "Failed to deserialize the package_todo.yml file at {}. Try deleting the file and running the `update` command to regenerate it.",
                    absolute_path_to_package_todo.display()
                )
            })?
        } else {
            PackageTodo::default()
        };

        Self::from_contents(
            package_yml_absolute_path,
            absolute_root,
            &yaml_contents,
            package_todo,
        )
    }

    pub fn from_contents(
        package_yml_absolute_path: &Path,
        absolute_root: &Path,
        package_yml_contents: &str,
        package_todo: PackageTodo,
    ) -> anyhow::Result<Self> {
        let pack_result = crate::yaml::from_str(package_yml_contents);
        let pack = match pack_result {
            Ok(pack) => pack,
            Err(e) => {
                anyhow::bail!(
                    "Failed to deserialize the YAML at {:?} with error: {:?}",
                    package_yml_absolute_path,
                    e
                )
            }
        };

        let package_yml_relative_path = package_yml_absolute_path
            .strip_prefix(absolute_root)
            .unwrap();
        let mut relative_path = package_yml_relative_path
            .parent()
            .context("Expected package to be in a parent directory")?
            .to_owned();

        let mut name = relative_path
            .to_str()
            .context("Non-unicode characters?")?
            .to_owned();
        let yml = package_yml_absolute_path;

        // Handle the root pack
        if name == *"" {
            name = String::from(".");
            relative_path = PathBuf::from(".");
        };

        let pack: Self = Self {
            yml: yml.to_path_buf(),
            name,
            relative_path,
            package_todo,
            ..pack
        };

        Ok(pack)
    }

    pub fn default_autoload_roots(&self) -> anyhow::Result<Vec<PathBuf>> {
        let root_pattern = self.yml.parent().unwrap().join("app").join("*");
        let concerns_pattern = root_pattern.join("concerns");
        let mut roots = expand_glob(&root_pattern.to_string_lossy())?;
        roots.extend(expand_glob(&concerns_pattern.to_string_lossy())?);

        Ok(roots)
    }

    pub fn relative_yml(&self) -> PathBuf {
        self.relative_path.join("package.yml")
    }

    pub(crate) const fn enforce_folder_privacy(&self) -> &CheckerSetting {
        if self.enforce_folder_privacy.is_none() {
            // enforce_folder_visibility is deprecated
            match &self.enforce_folder_visibility {
                Some(setting) => setting,
                None => &CheckerSetting::False,
            }
        } else {
            match &self.enforce_folder_privacy {
                Some(setting) => setting,
                None => &CheckerSetting::False,
            }
        }
    }

    /// `public_path`, relative to the project root. The configured value is
    /// relative to the pack, as it is in packwerk, and the root pack has no
    /// prefix to add.
    pub(crate) fn resolved_public_path(&self) -> PathBuf {
        let public_path = self
            .public_path
            .as_deref()
            .unwrap_or(Path::new(DEFAULT_PUBLIC_PATH));

        if self.relative_path == Path::new(".") {
            public_path.to_path_buf()
        } else {
            self.relative_path.join(public_path)
        }
    }

    pub(crate) fn add_dependency(&self, to_pack: &Self) -> Self {
        let mut new_pack = self.clone();
        new_pack.dependencies.insert(to_pack.name.clone());
        new_pack
    }

    pub(crate) fn ignores_for_enforcement(
        &self,
        enforcement: &str,
    ) -> Option<&HashSet<String>> {
        self.enforcement_globs_ignore.as_ref().and_then(|ignores| {
            ignores
                .iter()
                .find(|ignore| ignore.enforcements.contains(enforcement))
                .map(|ignore| &ignore.ignores)
        })
    }

    pub(crate) fn is_ignored(
        &self,
        file_path: &str,
        enforcement: &str,
    ) -> anyhow::Result<bool> {
        if let Some(ignore_rules) = self.ignores_for_enforcement(enforcement) {
            return ignored::is_ignored(ignore_rules, file_path);
        }
        Ok(false)
    }
}

fn serialize_sorted_hashset_of_strings<S>(
    value: &HashSet<String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    // Serialize in sorted order
    let mut value: Vec<&String> = value.iter().collect();
    value.sort();
    value.serialize(serializer)
}

/// An `ignores` entry, `None` when YAML reads it as null.
///
/// `Option<String>` cannot express this: serde-saphyr hands a tagged scalar to
/// `visit_some` whatever its value, so the empty scalar behind a bare `!`
/// fails as "null into string" before `deserialize_globs` can explain it.
/// `deserialize_any` reports it as unit instead.
struct GlobEntry(Option<String>);

impl<'de> Deserialize<'de> for GlobEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct GlobEntryVisitor;

        impl serde::de::Visitor<'_> for GlobEntryVisitor {
            type Value = GlobEntry;

            fn expecting(
                &self,
                f: &mut std::fmt::Formatter,
            ) -> std::fmt::Result {
                f.write_str(
                    "a glob. If YAML reads the entry as a number or a \
                     boolean, put quotation marks around it",
                )
            }

            fn visit_str<E>(self, glob: &str) -> Result<GlobEntry, E> {
                Ok(GlobEntry(Some(glob.to_string())))
            }

            fn visit_string<E>(self, glob: String) -> Result<GlobEntry, E> {
                Ok(GlobEntry(Some(glob)))
            }

            fn visit_unit<E>(self) -> Result<GlobEntry, E> {
                Ok(GlobEntry(None))
            }

            fn visit_none<E>(self) -> Result<GlobEntry, E> {
                Ok(GlobEntry(None))
            }
        }

        deserializer.deserialize_any(GlobEntryVisitor)
    }
}

/// Rejects bare `!` globs with a useful error. YAML reads them as null tags,
/// which would otherwise cause a misleading error or silently broaden
/// enforcement.
fn deserialize_globs<'de, D>(
    deserializer: D,
) -> Result<HashSet<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let globs: Vec<Option<String>> =
        Vec::<GlobEntry>::deserialize(deserializer)?
            .into_iter()
            .map(|GlobEntry(glob)| glob)
            .collect();

    if globs
        .iter()
        .any(|glob| glob.as_ref().is_none_or(|glob| glob.trim().is_empty()))
    {
        return Err(serde::de::Error::custom(
            "an `ignores` entry is empty. Put quotation marks around an \
             entry that starts with `!`, as in \"!packs/foo/**/*\", because \
             YAML reads an unquoted `!` as a tag",
        ));
    }

    Ok(globs.into_iter().flatten().collect())
}

fn serialize_sorted_option_hashset_of_strings<S>(
    value: &Option<HashSet<String>>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(value) => serialize_sorted_hashset_of_strings(value, serializer),
        None => serializer.serialize_none(),
    }
}

const DEFAULT_PUBLIC_PATH: &str = "app/public";

fn is_default_public_path(value: &Option<PathBuf>) -> bool {
    value
        .as_ref()
        .is_none_or(|value| value == Path::new(DEFAULT_PUBLIC_PATH))
}

const KEY_SORT_ORDER: &[&str] = &[
    "enforce_dependencies",
    "enforce_privacy",
    "enforce_layers",
    "enforce_visibility",
    "enforce_folder_privacy",
    "enforce_folder_visibility",
    "enforce_architecture",
    "layer",
    "public_path",
    "dependencies",
    "owner",
    "private_constants",
    "visible_to",
    "enforcement_globs_ignore",
    "metadata",
];

pub fn serialize_pack(pack: &Pack) -> String {
    let serialized = serde_json::to_value(pack).unwrap();
    let mapping = serialized.as_object().unwrap();

    // `preserve_order` makes this insertion order survive YAML serialization.
    let mut sorted_mapping = Map::new();
    for key in KEY_SORT_ORDER {
        if let Some(value) = mapping.get(*key) {
            sorted_mapping.insert((*key).to_string(), value.clone());
        }
    }
    for (key, value) in mapping {
        if !sorted_mapping.contains_key(key) {
            sorted_mapping.insert(key.clone(), value.clone());
        }
    }

    let yaml = crate::yaml::to_string(&Value::Object(sorted_mapping))
        .expect("a pack that deserialized must serialize");

    if yaml == "{}\n" { "".to_string() } else { yaml }
}

pub fn write_pack_to_disk(pack: &Pack) -> anyhow::Result<()> {
    let serialized_pack = serialize_pack(pack);
    let pack_dir = pack.yml.parent().ok_or_else(|| {
        anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Failed to get parent directory of pack {:?}", pack.yml),
        ))
    })?;

    std::fs::create_dir_all(pack_dir).map_err(|e| {
        anyhow::Error::new(e).context(format!(
            "Failed to create directory for pack {:?}",
            pack_dir
        ))
    })?;

    std::fs::write(&pack.yml, serialized_pack).map_err(|e| {
        anyhow::Error::new(e)
            .context(format!("Failed to write pack to disk {:?}", pack.yml))
    })?;

    Ok(())
}

fn serialize_checker_setting<S>(
    value: &Option<CheckerSetting>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(CheckerSetting::False) => serializer.serialize_bool(false),
        Some(CheckerSetting::True) => serializer.serialize_bool(true),
        Some(CheckerSetting::Strict) => serializer.serialize_str("strict"),
        None => serializer.serialize_none(),
    }
}

fn deserialize_checker_setting<'de, D>(
    deserializer: D,
) -> Result<Option<CheckerSetting>, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;

    match s.as_str() {
        "false" => Ok(Some(CheckerSetting::False)),
        "true" => Ok(Some(CheckerSetting::True)),
        "strict" => Ok(Some(CheckerSetting::Strict)),
        other => Err(serde::de::Error::custom(format!(
            "expected one of: false, true, strict, got `{}`",
            other
        ))),
    }
}

#[cfg(test)]
mod tests {
    use crate::test_util;

    use super::*;
    use pretty_assertions::assert_eq;

    fn reserialize_pack(pack_yml: &str) -> String {
        let deserialized_pack =
            crate::yaml::from_str::<Pack>(pack_yml).unwrap();
        serialize_pack(&deserialized_pack)
    }

    #[test]
    fn test_serde_sorted_dependencies() {
        let pack_yml = r#"
# some comment
dependencies:
  - packs/c
  - packs/a
  - packs/b
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
dependencies:
- packs/a
- packs/b
- packs/c
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_strict_enforcement_round_trips() {
        let pack_yml = "enforce_privacy: strict\n";
        assert_eq!(reserialize_pack(pack_yml), "enforce_privacy: strict\n");
    }

    #[test]
    fn test_serde_with_false_enforcement_round_trips() {
        let pack_yml = "enforce_privacy: false\n";
        assert_eq!(reserialize_pack(pack_yml), "enforce_privacy: false\n");
    }

    #[test]
    fn test_serde_with_an_invalid_enforcement() {
        let error = crate::yaml::from_str::<Pack>("enforce_privacy: banana\n")
            .expect_err("`banana` is not a valid checker setting");

        assert!(
            error
                .to_string()
                .contains("expected one of: false, true, strict"),
            "unexpected error message: {}",
            error
        );
    }

    #[test]
    fn test_serde_with_a_sequence_enforcement() {
        let error = crate::yaml::from_str::<Pack>("enforce_privacy:\n  - a\n")
            .expect_err("a sequence is not a valid checker setting");

        assert!(
            error.to_string().contains("string")
                && error.to_string().contains("enforce_privacy"),
            "the error should name the key and what it expected: {}",
            error
        );
    }

    #[test]
    fn test_serde_with_a_mapping_enforcement() {
        let error = crate::yaml::from_str::<Pack>("enforce_privacy:\n  a: b\n")
            .expect_err("a mapping is not a valid checker setting");

        assert!(
            error.to_string().contains("string")
                && error.to_string().contains("enforce_privacy"),
            "the error should name the key and what it expected: {}",
            error
        );
    }

    #[test]
    fn test_serde_public_path_keeps_its_sorted_position() {
        let pack_yml = "public_path: app/api\ndependencies:\n- packs/a\nenforce_privacy: true\n";

        assert_eq!(
            reserialize_pack(pack_yml),
            "enforce_privacy: true\npublic_path: app/api\ndependencies:\n- packs/a\n"
        );
    }

    #[test]
    fn test_serde_default_public_path_is_not_written() {
        let pack_yml = "enforce_privacy: true\npublic_path: app/public\n";

        assert_eq!(reserialize_pack(pack_yml), "enforce_privacy: true\n");
    }

    fn pack_with_yml(contents: &str) -> Pack {
        Pack::from_contents(
            Path::new("/app/packs/foo/package.yml"),
            Path::new("/app"),
            contents,
            PackageTodo::default(),
        )
        .unwrap()
    }

    #[test]
    fn test_resolved_public_path_defaults_to_app_public_in_the_pack() {
        assert_eq!(
            pack_with_yml("enforce_privacy: true\n").resolved_public_path(),
            PathBuf::from("packs/foo/app/public")
        );
    }

    #[test]
    fn test_resolved_public_path_is_relative_to_the_pack() {
        assert_eq!(
            pack_with_yml("public_path: app/api\n").resolved_public_path(),
            PathBuf::from("packs/foo/app/api")
        );
    }

    #[test]
    fn test_resolved_public_path_of_the_root_pack_is_not_prefixed() {
        let root_pack = Pack::from_contents(
            Path::new("/app/package.yml"),
            Path::new("/app"),
            "public_path: app/api\n",
            PackageTodo::default(),
        )
        .unwrap();

        assert_eq!(root_pack.resolved_public_path(), PathBuf::from("app/api"));
        assert_eq!(
            pack_with_yml("").resolved_public_path(),
            PathBuf::from("packs/foo/app/public")
        );
    }

    #[test]
    fn test_from_contents_with_unparseable_yaml() {
        let error = Pack::from_contents(
            Path::new("packs/foo/package.yml"),
            Path::new("."),
            "enforce_privacy: banana\n",
            PackageTodo::default(),
        )
        .expect_err("`banana` is not a valid checker setting");

        assert!(
            error
                .to_string()
                .contains("Failed to deserialize the YAML at"),
            "unexpected error message: {}",
            error
        );
    }

    #[test]
    fn test_from_path_with_a_missing_package_yml() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let missing = temp_dir.path().join("packs/foo/package.yml");

        let error = Pack::from_path(&missing, temp_dir.path())
            .expect_err("a missing package.yml should be an error");

        assert!(
            format!("{:#}", error).contains("Failed to open the YAML file at"),
            "unexpected error message: {:#}",
            error
        );
    }

    #[test]
    fn test_write_pack_to_disk_creates_missing_directories() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let yml = temp_dir.path().join("packs/foo/package.yml");

        let pack = Pack {
            name: "packs/foo".to_string(),
            yml: yml.clone(),
            enforce_dependencies: Some(CheckerSetting::True),
            ..Pack::default()
        };

        write_pack_to_disk(&pack).unwrap();

        assert_eq!(
            std::fs::read_to_string(&yml).unwrap(),
            "enforce_dependencies: true\n"
        );
    }

    #[test]
    fn test_serde_with_enforcements() {
        let pack_yml = r#"
# some comment
enforce_privacy: true
enforce_dependencies: strict
dependencies:
  - packs/c
  - packs/a
  - packs/b
foobar: true
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
enforce_dependencies: strict
enforce_privacy: true
dependencies:
- packs/a
- packs/b
- packs/c
foobar: true
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_arbitrary_client_keys() {
        let pack_yml = r#"
# some comment
dependencies:
  - packs/c
  - packs/a
  - packs/b
foobar: true
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
dependencies:
- packs/a
- packs/b
- packs/c
foobar: true
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_duplicate_dependencies() {
        let pack_yml = r#"
dependencies:
  - packs/a
  - packs/b
  - packs/a
  - packs/a
  - packs/a
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
dependencies:
- packs/a
- packs/b
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_explicitly_empty_visible() {
        let pack_yml = r#"
visible_to:
  - packs/c
  - packs/a
  - packs/b
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
visible_to:
- packs/a
- packs/b
- packs/c
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_metadata() {
        let pack_yml = r#"
enforce_dependencies: false
metadata:
  foobar: true
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
enforce_dependencies: false
metadata:
  foobar: true
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_many_fields() {
        let pack_yml = r#"
enforce_dependencies: true
enforce_privacy: true
dependencies:
- packs/utilities
enforce_architecture: true
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
enforce_dependencies: true
enforce_privacy: true
enforce_architecture: true
dependencies:
- packs/utilities
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_serde_with_owner() {
        let pack_yml = r#"
owner: Foobar
enforce_dependencies: true
"#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#"
enforce_dependencies: true
owner: Foobar
"#
        .trim_start();

        assert_eq!(expected, actual)
    }

    // The compiled ignore rules are cached between calls, so the answers must
    // not drift and must stay keyed to the enforcement that asked.
    #[test]
    fn test_is_ignored_per_enforcement() -> anyhow::Result<()> {
        let pack = Pack {
            enforcement_globs_ignore: Some(vec![EnforcementGlobsIgnore {
                enforcements: HashSet::from(["privacy".to_string()]),
                ignores: HashSet::from([
                    "packs/foo/**".to_string(),
                    "!packs/foo/app/public/**".to_string(),
                ]),
                reason: "deprecated foo".to_string(),
            }]),
            ..Pack::default()
        };

        for _ in 0..3 {
            assert!(
                pack.is_ignored("packs/foo/app/services/my.rb", "privacy")?
            );
            assert!(!pack.is_ignored("packs/foo/app/public/my.rb", "privacy")?);
            assert!(
                !pack.is_ignored("packs/bar/app/services/my.rb", "privacy")?
            );
            // No rule names `layer`, so nothing is ignored for it.
            assert!(!pack.is_ignored("packs/foo/app/services/my.rb", "layer")?);
        }

        Ok(())
    }

    #[test]
    fn test_serde_with_enforcement_globs() {
        let pack_yml = r#"
enforcement_globs_ignore:
  - enforcements:
      - privacy
    ignores:
      - "**/*"
      - "!packs/foo"
    reason: "deprecated foo"
  - enforcements:
      - layer
    ignores:
      - packs/bar
    reason: "deprecated bar"
        "#
        .trim_start();

        let pack: Result<Pack, _> = crate::yaml::from_str(pack_yml);
        let pack = pack.unwrap();
        assert_eq!(
            pack.clone().enforcement_globs_ignore.unwrap(),
            vec![
                EnforcementGlobsIgnore {
                    enforcements: HashSet::from(["privacy".to_string()]),
                    ignores: HashSet::from([
                        "**/*".to_string(),
                        "!packs/foo".to_string()
                    ]),
                    reason: "deprecated foo".to_string(),
                },
                EnforcementGlobsIgnore {
                    enforcements: HashSet::from(["layer".to_string()]),
                    ignores: HashSet::from(["packs/bar".to_string()]),
                    reason: "deprecated bar".to_string(),
                },
            ]
        );

        let reserialized = reserialize_pack(pack_yml);
        let re_pack: Result<Pack, _> = crate::yaml::from_str(&reserialized);
        let re_pack = re_pack.unwrap();
        assert_eq!(pack, re_pack);

        assert_eq!(
            pack.ignores_for_enforcement("privacy"),
            Some(&{
                HashSet::from(["**/*".to_string(), "!packs/foo".to_string()])
            })
        );
        assert_eq!(pack.ignores_for_enforcement("nope"), None);
    }

    // YAML reads a bare `!` as a tag, so an unquoted allow-list entry
    // deserializes to an empty scalar and the rule it was meant to narrow
    // silently widens to everything.
    #[test]
    fn test_serde_rejects_an_unquoted_allow_list_glob() {
        let pack_yml = r#"
enforcement_globs_ignore:
  - enforcements:
      - privacy
    ignores:
      - "**/*"
      - !packs/foo/**/*
        "#
        .trim_start();

        let error = crate::yaml::from_str::<Pack>(pack_yml).unwrap_err();
        assert!(
            error.to_string().contains("`ignores` entry is empty"),
            "{error}"
        );
    }

    // Psych reads `012` as 10 and `yes` as true, and packwerk cannot match
    // a path against either, so such an entry is an error, not a glob.
    #[test]
    fn test_serde_rejects_an_ignores_entry_that_is_not_a_string() {
        for entry in ["012", "yes", "1.50"] {
            let pack_yml = format!(
                "enforcement_globs_ignore:\n  - enforcements:\n      - \
                 privacy\n    ignores:\n      - {entry}\n"
            );

            let error = crate::yaml::from_str::<Pack>(&pack_yml).unwrap_err();
            assert!(
                error.to_string().contains("put quotation marks around it"),
                "{entry}: {error}"
            );
        }
    }

    #[test]
    fn test_serde_keeps_quoted_ignores_entries_verbatim() {
        let pack_yml = r#"
enforcement_globs_ignore:
  - enforcements:
      - privacy
    ignores:
      - "012"
      - "!packs/foo/**/*"
      - packs/bar/**/*
"#
        .trim_start();

        let pack = crate::yaml::from_str::<Pack>(pack_yml).unwrap();
        assert_eq!(
            pack.ignores_for_enforcement("privacy"),
            Some(&HashSet::from([
                "012".to_string(),
                "!packs/foo/**/*".to_string(),
                "packs/bar/**/*".to_string(),
            ]))
        );
    }

    #[test]
    fn test_serde_with_empty_pack() {
        let pack_yml = r#""#;

        let actual = reserialize_pack(pack_yml);

        let expected = r#""#.trim_start();

        assert_eq!(expected, actual)
    }

    #[test]
    fn test_autoload_roots() {
        let root = test_util::get_absolute_root(test_util::SIMPLE_APP);
        let pack =
            Pack::from_path(root.join("package.yml").as_path(), root.as_path());
        assert!(pack.is_ok());

        let actual = pack.unwrap().default_autoload_roots().unwrap();
        let expected =
            vec![root.join("app/company_data"), root.join("app/services")];
        assert_eq!(expected, actual)
    }

    #[test]
    fn test_all_recorded_violations() -> anyhow::Result<()> {
        let root = test_util::get_absolute_root(
            "tests/fixtures/contains_package_todo",
        );
        let pack = Pack::from_path(
            root.join("packs/foo/package.yml").as_path(),
            root.as_path(),
        )?;

        let mut actual = pack.all_violations();
        actual.sort_by(|a, b| a.file.cmp(&b.file));

        let expected = vec![
            ViolationIdentifier {
                violation_type: "dependency".to_string(),
                strict: false,
                file: "packs/foo/app/services/foo.rb".to_string(),
                constant_name: "::Bar".to_string(),
                referencing_pack_name: "packs/foo".to_string(),
                defining_pack_name: "packs/bar".to_string(),
            },
            ViolationIdentifier {
                violation_type: "dependency".to_string(),
                strict: false,
                file: "packs/foo/app/services/other_foo.rb".to_string(),
                constant_name: "::Bar".to_string(),
                referencing_pack_name: "packs/foo".to_string(),
                defining_pack_name: "packs/bar".to_string(),
            },
        ];

        assert_eq!(expected, actual);

        Ok(())
    }
}
