//! `JUnit` XML for `nabi test --format=junit`: a `<testsuite>` per harness
//! executable, a `<testcase>` per test, its captured output in
//! `<system-out>` (and a failure's body).

use std::io::Write;
use std::time::Duration;

/// The tests of one harness executable.
#[derive(Clone, Debug, Default)]
pub struct Suite {
    pub name: String,
    pub cases: Vec<Case>,
    pub time: Duration,
}

/// A test as it ended.
#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    pub time: Duration,
    pub end: End,
    /// Its stdout and stderr, in the order they came.
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Passed,
    /// `failure`'s `type` (`failed`, `timeout`) and message.
    Failed(&'static str, String),
    /// Why, maybe empty.
    Skipped(String),
}

impl Suite {
    fn count(&self, f: impl Fn(&End) -> bool) -> usize {
        self.cases.iter().filter(|c| f(&c.end)).count()
    }

    fn failures(&self) -> usize {
        self.count(|e| matches!(e, End::Failed(..)))
    }

    fn skipped(&self) -> usize {
        self.count(|e| matches!(e, End::Skipped(_)))
    }
}

/// Write `suites` as one `<testsuites>` document.
pub fn write(out: &mut dyn Write, suites: &[Suite]) -> std::io::Result<()> {
    let tests: usize = suites.iter().map(|s| s.cases.len()).sum();
    let failures: usize = suites.iter().map(Suite::failures).sum();
    let skipped: usize = suites.iter().map(Suite::skipped).sum();
    let time: Duration = suites.iter().map(|s| s.time).sum();
    writeln!(out, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        out,
        "<testsuites name=\"nabi test\" tests=\"{tests}\" failures=\"{failures}\" errors=\"0\" \
         skipped=\"{skipped}\" time=\"{}\">",
        secs(time)
    )?;
    for s in suites {
        writeln!(
            out,
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"0\" skipped=\"{}\" \
             time=\"{}\">",
            escape(&s.name),
            s.cases.len(),
            s.failures(),
            s.skipped(),
            secs(s.time)
        )?;
        for c in &s.cases {
            write!(
                out,
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{}\"",
                escape(&c.name),
                escape(&s.name),
                secs(c.time)
            )?;
            if c.end == End::Passed && c.output.is_empty() {
                writeln!(out, "/>")?;
                continue;
            }
            writeln!(out, ">")?;
            match &c.end {
                End::Passed => {}
                End::Failed(ty, why) => {
                    let why = if why.is_empty() { "failed" } else { why };
                    write!(
                        out,
                        "      <failure type=\"{ty}\" message=\"{}\"",
                        escape(why)
                    )?;
                    // The output again as its body: what Jenkins shows
                    // as the failure's trace.
                    if c.output.is_empty() {
                        writeln!(out, "/>")?;
                    } else {
                        writeln!(out, ">{}</failure>", escape(&c.output))?;
                    }
                }
                End::Skipped(why) if why.is_empty() => writeln!(out, "      <skipped/>")?,
                End::Skipped(why) => {
                    writeln!(out, "      <skipped message=\"{}\"/>", escape(why))?;
                }
            }
            if !c.output.is_empty() {
                writeln!(out, "      <system-out>{}</system-out>", escape(&c.output))?;
            }
            writeln!(out, "    </testcase>")?;
        }
        writeln!(out, "  </testsuite>")?;
    }
    writeln!(out, "</testsuites>")?;
    out.flush()
}

/// Seconds, to the millisecond.
fn secs(d: Duration) -> String {
    format!("{:.3}", d.as_secs_f64())
}

/// `s` as XML text or attribute value. A character XML 1.0 cannot hold
/// (a control character but tab and newline) becomes U+FFFD; a carriage
/// return is kept as a reference so a parser does not fold it.
#[must_use]
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 || matches!(c, '\u{FFFE}' | '\u{FFFF}') => {
                out.push('\u{FFFD}');
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Case, End, Suite, escape, write};
    use std::time::Duration;

    #[test]
    fn escapes() {
        assert_eq!(escape("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(escape("x\u{1b}[0m\r\n"), "x\u{FFFD}[0m&#13;\n");
    }

    #[test]
    fn document() {
        let case = |name: &str, end| Case {
            name: name.to_owned(),
            time: Duration::from_millis(5),
            end,
            output: String::new(),
        };
        let mut boom = case("boom", End::Failed("failed", "exit 1".to_owned()));
        boom.output = "panicked at <x>\n".to_owned();
        let suite = Suite {
            name: "p-test".to_owned(),
            cases: vec![
                case("ok", End::Passed),
                boom,
                case("slow", End::Skipped(String::new())),
            ],
            time: Duration::from_millis(15),
        };
        let mut out = Vec::new();
        write(&mut out, &[suite]).unwrap();
        let xml = String::from_utf8(out).unwrap();
        assert!(xml.contains("tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\""));
        assert!(xml.contains("<testcase name=\"ok\" classname=\"p-test\" time=\"0.005\"/>"));
        assert!(xml.contains(
            "<failure type=\"failed\" message=\"exit 1\">panicked at &lt;x&gt;\n</failure>"
        ));
        assert!(xml.contains("<system-out>panicked at &lt;x&gt;\n</system-out>"));
        assert!(xml.contains("<skipped/>"));
    }
}
