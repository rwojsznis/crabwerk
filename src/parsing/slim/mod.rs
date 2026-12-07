//! Slim templates: an extension of packwerk, which reads no Slim at all.
//!
//! The slim gem compiles a template to Ruby, but calling it would put a Ruby
//! runtime and Bundler under a static binary that runs in git hooks. So
//! [`parser`] ports the gem's parser, and [`generator`] ports the filters that
//! complete the Ruby it reads (`DoInserter`, `EndInserter`, `Controls`). The
//! HTML is dropped: a reference check needs only the Ruby, and where in the
//! template each piece of it came from.

mod generator;
mod parser;

use std::path::Path;

use crate::file_utils::file_read_contents;
use crate::{
    Configuration, ProcessedFile,
    parsing::{Range, RubyParser},
};

use generator::SourceMap;

pub fn process_from_path(
    path: &Path,
    configuration: &Configuration,
    parse_ruby: RubyParser,
) -> anyhow::Result<ProcessedFile> {
    let contents = file_read_contents(path)?;
    Ok(process_from_contents(
        &contents,
        path,
        configuration,
        parse_ruby,
    ))
}

fn process_from_contents(
    template: &str,
    path: &Path,
    configuration: &Configuration,
    parse_ruby: RubyParser,
) -> ProcessedFile {
    let (ruby, source_map) = convert(template);
    let processed_file = parse_ruby(ruby, path, configuration);

    let unresolved_references = processed_file
        .unresolved_references
        .into_iter()
        .map(|mut reference| {
            reference.location =
                template_range(&source_map, &reference.location);
            reference
        })
        .collect();

    ProcessedFile {
        absolute_path: path.to_path_buf(),
        unresolved_references,
        // As for ERB: Zeitwerk autoloads no template, so nothing in one is a
        // definition.
        definitions: vec![],
        sigils: processed_file.sigils,
    }
}

/// The Ruby of a template, which has one line for each template line, and
/// the map from its columns back to the template's.
fn convert(template: &str) -> (String, SourceMap) {
    generator::generate(&parser::parse(template))
}

/// The lines need no translation, since the Ruby keeps every reference on its
/// template line. A column that came from no template text becomes 0.
fn template_range(source_map: &SourceMap, range: &Range) -> Range {
    // The end column is one past the last byte, counted from 1.
    let end_col = range
        .end_col
        .checked_sub(2)
        .and_then(|last| source_map.template_column(range.end_row, last))
        .map_or(0, |last| last + 2);

    Range {
        start_row: range.start_row,
        start_col: source_map
            .template_column(range.start_row, range.start_col)
            .unwrap_or(0),
        end_row: range.end_row,
        end_col,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::parsing::ParsedDefinition;
    use crate::parsing::ruby::experimental::parser::process_from_contents as experimental;
    use crate::parsing::ruby::packwerk::parser::process_from_contents as packwerk;

    type Located = (String, usize, usize);

    fn parse_errors(ruby: &str) -> Vec<String> {
        ruby_prism::parse(ruby.as_bytes())
            .errors()
            .map(|error| {
                let line =
                    ruby[..error.location().start() as usize].lines().count();
                format!(
                    "line {line}: {}",
                    String::from_utf8_lossy(error.message())
                )
            })
            .collect()
    }

    fn process(template: &str, parse_ruby: RubyParser) -> ProcessedFile {
        let (ruby, _) = convert(template);
        let errors = parse_errors(&ruby);
        assert!(errors.is_empty(), "{errors:#?} in\n{ruby}");

        process_from_contents(
            template,
            &PathBuf::from("app/views/foo/show.html.slim"),
            &Configuration::default(),
            parse_ruby,
        )
    }

    /// Each reference's constant, template line and column.
    fn references(template: &str) -> Vec<Located> {
        process(template, packwerk)
            .unresolved_references
            .into_iter()
            .map(|reference| {
                let location = reference.location;
                (reference.name, location.start_row, location.start_col)
            })
            .collect()
    }

    /// Where each name first appears in the template, as `references` gives
    /// it: the line counted from 1, the byte column from 0.
    fn located(template: &str, names: &[&str]) -> Vec<Located> {
        names
            .iter()
            .map(|name| {
                let (index, line) = template
                    .lines()
                    .enumerate()
                    .find(|(_, line)| line.contains(name))
                    .unwrap_or_else(|| panic!("{name} is not in the template"));
                (name.to_string(), index + 1, line.find(name).unwrap())
            })
            .collect()
    }

    fn assert_references(template: &str, names: &[&str]) {
        assert_eq!(located(template, names), references(template));
    }

    #[test]
    fn control_line() {
        assert_references("- Foo.bar", &["Foo"]);
    }

    #[test]
    fn output_lines() {
        let template = "\
= Foo
== Bar
=> Baz
=< Qux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux"]);
    }

    #[test]
    fn output_after_a_tag() {
        let template = "\
td = Foo
.cls== Bar
p= Baz
p=' Qux
span=> Quux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux", "Quux"]);
    }

    #[test]
    fn if_elsif_else() {
        let template = "\
- if Foo.on?
  p = Bar
- elsif Baz.on?
  p Hello
- else
  = Qux
p = Quux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux", "Quux"]);
    }

    #[test]
    fn unless() {
        let template = "\
- unless Foo.on?
  p = Bar
p = Baz
";
        assert_references(template, &["Foo", "Bar", "Baz"]);
    }

    #[test]
    fn case_with_when_at_the_same_indentation() {
        let template = "\
- case Foo.kind
- when :a
  = Bar
- when Baz
  = Qux
p = Quux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux", "Quux"]);
    }

    #[test]
    fn case_with_nested_when() {
        let template = "\
- case Foo.kind
  - when :a
    = Bar
  - else
    = Baz
p = Qux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux"]);
    }

    #[test]
    fn blocks_with_do() {
        let template = "\
- Foo.each do |item|
  = item
= form_with model: Bar do |f|
  = f.text_field :name
= Baz
";
        assert_references(template, &["Foo", "Bar", "Baz"]);
    }

    #[test]
    fn do_is_added_to_a_block_that_lacks_it() {
        let template = "\
- Foo.each
  | hello
= link_to Bar.path
  | text
= Baz
";
        assert_references(template, &["Foo", "Bar", "Baz"]);
    }

    #[test]
    fn loops_and_rescue() {
        let template = "\
- while Foo.next?
  | a
- until Bar.done?
  | b
- for item in Baz.all
  = item
- begin
  = Qux.call
- rescue Quux::Error
  | failed
- ensure
  - Corge.done
p = Grault
";
        assert_references(
            template,
            &["Foo", "Bar", "Baz", "Qux", "Quux::Error", "Corge", "Grault"],
        );
    }

    #[test]
    fn blocks_close_on_dedent_and_at_the_end() {
        let template = "\
div
  - if Foo
    - if Bar
      p = Baz
  p = Qux
- Quux.each do |x|
  - if x
    = Corge";
        assert_references(
            template,
            &["Foo", "Bar", "Baz", "Qux", "Quux", "Corge"],
        );
    }

    #[test]
    fn a_column_is_kept_after_an_inserted_end() {
        // The Ruby closes the `if` on the line of `Bar`, before it.
        let template = "\
- if Foo
  | a
= Bar
";
        assert_references(template, &["Foo", "Bar"]);
    }

    #[test]
    fn line_continuation() {
        let template = "\
= link_to Foo.name,
  Bar.path,
  class: \"x\"
- x = [Baz, \\
  Qux]
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux"]);
    }

    #[test]
    fn attributes() {
        let template = "\
a href=Foo.path title=\"#{Bar.title}\" data-x=Baz
a href='#{Qux}' class=[Quux.css, \"x\"]
input type=\"checkbox\" checked=Corge.on?
";
        assert_references(
            template,
            &["Foo", "Bar", "Baz", "Qux", "Quux", "Corge"],
        );
    }

    #[test]
    fn wrapped_attributes() {
        let template = "\
a(href=Foo.path class=[\"x\", Bar.css])
a[href=Baz.path]
a{href=Qux.path}
a(href=Quux.path
  title=Corge.title
  disabled) Text
";
        assert_references(
            template,
            &["Foo", "Bar", "Baz", "Qux", "Quux", "Corge"],
        );
    }

    #[test]
    fn attribute_values_over_several_lines() {
        let template = "\
a(href=link(Foo,
  Bar) title=t(Baz, \\
  Qux)) Text
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux"]);
    }

    #[test]
    fn splats() {
        let template = "\
.box*Foo.attrs
div*{data: Bar.data}
a(*Baz.attrs href=\"x\")
*Qux.tag_attrs
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux"]);
    }

    #[test]
    fn boolean_attributes() {
        let template = "\
input(disabled value=Foo)
input[type=\"checkbox\" checked]
p = Bar
";
        assert_references(template, &["Foo", "Bar"]);
    }

    #[test]
    fn interpolation_in_text() {
        let template = "\
| Hello #{Foo.name}
' World #{Bar}
p Inline #{Baz}
  and on the next line #{Qux}
<div class=\"#{Quux}\">
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux", "Quux"]);
    }

    #[test]
    fn escaped_and_unescaped_interpolation() {
        let template = "| \\#{NotRuby} #{{Foo}} #{\"#{Bar}\"}";
        assert_references(template, &["Foo", "Bar"]);
    }

    #[test]
    fn embedded_engines() {
        let template = "\
javascript:
  var x = #{Foo.to_json};
css:
  .a { color: #{Bar}; }
scss:
  .b { width: #{$width}; }
markdown:
  # Title #{Baz}
ruby:
  x = Qux.new
  y = x.call
p = Quux
";
        assert_references(template, &["Foo", "Bar", "Baz", "Qux", "Quux"]);
    }

    #[test]
    fn comments() {
        let template = "\
/ Foo is in a code comment
  and so is Bar
/! HTML comment #{Baz}
/! Qux is HTML comment text
p = Quux
";
        assert_references(template, &["Baz", "Quux"]);
    }

    #[test]
    fn doctype_and_plain_text() {
        let template = "\
doctype html
html
  body
    p Foo is plain text
    | Bar too
    <p>Baz as well</p>
";
        assert_references(template, &[]);
    }

    #[test]
    fn yield_in_a_layout() {
        let template = "\
- Foo.wrap do
  == yield
= yield :sidebar if Bar.on?
";
        assert_references(template, &["Foo", "Bar"]);
    }

    #[test]
    fn block_expansion() {
        let template = "\
ul: li: a href=Foo.path = Bar
ul: li
  = Baz
";
        assert_references(template, &["Foo", "Bar", "Baz"]);
    }

    #[test]
    fn a_template_defines_no_constant() {
        // Rails refuses a class in a template, and so does Prism, in the
        // method that the Ruby is wrapped in. The tree it recovers still
        // holds the class.
        let template = "\
ruby:
  class Foo
    def call; end
  end
";
        let processed_file = process_from_contents(
            template,
            &PathBuf::from("app/views/foo/show.html.slim"),
            &Configuration::default(),
            experimental,
        );

        assert_eq!(vec![] as Vec<ParsedDefinition>, processed_file.definitions);
    }

    #[test]
    fn the_experimental_parser_reads_the_same_references() {
        let template = "\
- if Foo.on?
  a href=Bar.path = Baz
";
        let references: Vec<Located> = process(template, experimental)
            .unresolved_references
            .into_iter()
            .map(|reference| {
                let location = reference.location;
                (reference.name, location.start_row, location.start_col)
            })
            .collect();

        assert_eq!(located(template, &["Foo", "Bar", "Baz"]), references);
    }

    /// Run on demand against a real application:
    /// `CRABWERK_SLIM_CORPUS=/path/to/app cargo test -- --ignored`
    #[test]
    #[ignore = "reads the templates under $CRABWERK_SLIM_CORPUS"]
    fn a_corpus_converts_without_parse_errors() {
        let root = std::env::var("CRABWERK_SLIM_CORPUS")
            .expect("CRABWERK_SLIM_CORPUS names a directory");
        let pattern = format!("{}/**/*.slim", root.trim_end_matches('/'));

        let mut converted = 0;
        let mut failures = vec![];
        for path in glob::glob(&pattern).unwrap().flatten() {
            let template = std::fs::read_to_string(&path).unwrap();
            let (ruby, _) = convert(&template);
            let errors = parse_errors(&ruby);
            if !errors.is_empty() {
                failures.push(format!("{}: {errors:#?}", path.display()));
            }
            converted += 1;
        }

        assert!(converted > 0, "no .slim file under {root}");
        assert!(
            failures.is_empty(),
            "{} of {converted} templates do not parse:\n{}",
            failures.len(),
            failures.join("\n")
        );
        eprintln!("{converted} templates converted without parse errors");
    }
}
