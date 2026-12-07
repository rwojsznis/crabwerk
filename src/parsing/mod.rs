use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub mod ruby;
pub use ruby::experimental::parser::process_from_path as process_from_ruby_path_experimental;
pub use ruby::packwerk::parser::process_from_path as process_from_ruby_path;
mod erb;
pub use erb::experimental::parser::process_from_path as process_from_erb_path_experimental;
pub use erb::packwerk::parser::process_from_path as process_from_erb_path;
mod slim;

/// A template is converted to Ruby and then read by one of the two Ruby
/// parsers, so the template modules take the parser as an argument.
type RubyParser = fn(String, &Path, &Configuration) -> ProcessedFile;

use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};
use serde::{Deserialize, Serialize};

use super::{
    Configuration, ProcessedFile,
    file_utils::{SupportedFileType, get_file_type},
};

pub fn process_file(
    path: &Path,
    configuration: &Configuration,
) -> anyhow::Result<ProcessedFile> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        process_file_inner(path, configuration)
    }));

    match result {
        Ok(result) => result,
        Err(payload) => {
            eprintln!("Panicked while processing {}", path.display());
            std::panic::resume_unwind(payload)
        }
    }
}

fn process_file_inner(
    path: &Path,
    configuration: &Configuration,
) -> anyhow::Result<ProcessedFile> {
    let file_type_option = get_file_type(path);

    file_type_option.map_or_else(
        || {
            // Later, we can perhaps have this error, since in theory the Configuration.intersect
            // method should make sure we never get any files we can't handle.
            Ok(ProcessedFile {
                absolute_path: path.to_path_buf(),
                unresolved_references: vec![],
                definitions: vec![], // TODO
                sigils: vec![],
            })
        },
        |file_type| match file_type {
            SupportedFileType::Ruby => {
                if configuration.experimental_parser {
                    process_from_ruby_path_experimental(path, configuration)
                } else {
                    process_from_ruby_path(path, configuration)
                }
            }
            SupportedFileType::Erb => {
                if configuration.experimental_parser {
                    process_from_erb_path_experimental(path, configuration)
                } else {
                    process_from_erb_path(path, configuration)
                }
            }
            SupportedFileType::Slim => {
                let parse_ruby: RubyParser =
                    if configuration.experimental_parser {
                        ruby::experimental::parser::process_from_contents
                    } else {
                        ruby::packwerk::parser::process_from_contents
                    };
                slim::process_from_path(path, configuration, parse_ruby)
            }
        },
    )
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Clone)]
pub struct UnresolvedReference {
    pub name: String,
    pub namespace_path: Vec<String>,
    pub location: Range,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Clone, Default)]
pub struct Range {
    pub start_row: usize,
    pub start_col: usize,
    pub end_row: usize,
    pub end_col: usize,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Clone, Eq)]
pub struct ParsedDefinition {
    pub fully_qualified_name: String,
    pub location: Range,
}

pub fn process_files(
    paths: &HashSet<PathBuf>,
    configuration: &Configuration,
) -> anyhow::Result<Vec<ProcessedFile>> {
    paths
        .par_iter()
        .map(|absolute_path| process_file(absolute_path, configuration))
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::file_utils::get_file_type;

    use super::*;

    fn assert_is_ruby(filename: &str) {
        assert_eq!(
            SupportedFileType::Ruby,
            get_file_type(Path::new(filename)).expect("Should be supported")
        )
    }

    fn assert_is_erb(filename: &str) {
        assert_eq!(
            SupportedFileType::Erb,
            get_file_type(Path::new(filename)).expect("Should be supported")
        )
    }

    #[test]
    fn identifies_ruby_files() {
        assert_is_ruby("foo.rb");
        assert_is_ruby("foo.rake");
        assert_is_ruby("Gemfile");
        assert_is_ruby("my_gem.gemspec");
    }

    #[test]
    fn identifies_erb_files() {
        assert_is_erb("foo.erb");
    }

    #[test]
    fn identifies_slim_files() {
        assert_eq!(
            SupportedFileType::Slim,
            get_file_type(Path::new("foo.html.slim"))
                .expect("Should be supported")
        )
    }
}
