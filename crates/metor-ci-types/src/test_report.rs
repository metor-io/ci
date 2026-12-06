//! Test cases: the contents of a test report's blob, and the JUnit parser (plan 20 §6, D186).
//!
//! The runner and the CLI parse reports; the server never parses XML. A report's blob is the
//! JSON array of its [`TestCase`]s, and its object carries their [`TestCounts`].

use serde::{Deserialize, Serialize};

use crate::artifact::TestCounts;

/// The most output a case keeps, in bytes. Longer output keeps its end, where the failure
/// usually is.
pub const MAX_CASE_OUTPUT: usize = 16 * 1024;

/// One test case of a report.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TestCase {
    /// The suite that holds it, or `""` when the report names none.
    pub suite: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classname: Option<String>,
    pub status: TestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The failure's, error's or skip's message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The failure text, stdout and stderr, for cases that didn't pass. At most
    /// [`MAX_CASE_OUTPUT`] bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// How a test case ended.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    /// An assertion failed.
    Failed,
    /// The test couldn't run to an assertion, such as a panic outside one or a crash.
    Errored,
    Skipped,
}

impl TestCounts {
    /// Counts `cases`, with `duration_ms` as the report's own run time.
    pub fn of(cases: &[TestCase], duration_ms: Option<u64>) -> Self {
        let mut c = Self {
            duration_ms,
            ..Self::default()
        };
        for case in cases {
            let n = match case.status {
                TestStatus::Passed => &mut c.passed,
                TestStatus::Failed => &mut c.failed,
                TestStatus::Errored => &mut c.errored,
                TestStatus::Skipped => &mut c.skipped,
            };
            *n += 1;
        }
        c
    }
}

/// The cases of a parsed report, and its totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestReport {
    pub cases: Vec<TestCase>,
    pub counts: TestCounts,
}

/// A report that isn't JUnit XML.
#[cfg(feature = "junit")]
#[derive(Debug, thiserror::Error)]
pub enum JunitError {
    #[error("not XML: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("the root element is <{0}>, not <testsuites> or <testsuite>")]
    Root(String),
}

#[cfg(feature = "junit")]
crate::coded_diagnostic!(JunitError, |_e| crate::codes::Code::TestReportParseFailed);

#[cfg(feature = "junit")]
impl TestReport {
    /// Parses JUnit XML in the dialects of Ant, Maven Surefire, pytest, cargo-nextest and jest.
    ///
    /// Every `<testcase>` counts once, under its nearest `<testsuite>`. A `<failure>` makes it
    /// failed, an `<error>` errored and a `<skipped>` skipped; nextest's retries
    /// (`<flakyFailure>`, `<rerunFailure>`) don't change the result. The report's run time is
    /// the root's `time`, else the sum of its suites'.
    pub fn parse_junit(xml: &str) -> Result<Self, JunitError> {
        let doc = roxmltree::Document::parse(xml)?;
        let root = doc.root_element();
        let duration_ms = match root.tag_name().name() {
            "testsuites" => seconds(root).or_else(|| {
                let suites: Vec<_> = root
                    .children()
                    .filter(|n| n.has_tag_name("testsuite"))
                    .collect();
                let times: Option<Vec<u64>> = suites.iter().map(|s| seconds(*s)).collect();
                times.filter(|t| !t.is_empty()).map(|t| t.into_iter().sum())
            }),
            "testsuite" => seconds(root),
            other => return Err(JunitError::Root(other.to_owned())),
        };
        let cases: Vec<TestCase> = root
            .descendants()
            .filter(|n| n.has_tag_name("testcase"))
            .map(case)
            .collect();
        Ok(Self {
            counts: TestCounts::of(&cases, duration_ms),
            cases,
        })
    }
}

/// A `time` attribute in seconds, as milliseconds.
#[cfg(feature = "junit")]
fn seconds(n: roxmltree::Node) -> Option<u64> {
    let secs: f64 = n.attribute("time")?.trim().replace(',', "").parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| (secs * 1000.0).round() as u64)
}

#[cfg(feature = "junit")]
fn case(n: roxmltree::Node) -> TestCase {
    let suite = n
        .ancestors()
        .find(|a| a.has_tag_name("testsuite"))
        .and_then(|s| s.attribute("name"))
        .unwrap_or_default()
        .to_owned();
    let child = |tag: &str| n.children().find(|c| c.has_tag_name(tag));
    let (status, outcome) = if let Some(f) = child("failure") {
        (TestStatus::Failed, Some(f))
    } else if let Some(e) = child("error") {
        (TestStatus::Errored, Some(e))
    } else if let Some(s) = child("skipped") {
        (TestStatus::Skipped, Some(s))
    } else {
        (TestStatus::Passed, None)
    };
    let message = outcome.and_then(|o| {
        o.attribute("message")
            .or_else(|| o.attribute("type"))
            .map(str::to_owned)
    });
    let output = match status {
        TestStatus::Failed | TestStatus::Errored => {
            let parts: Vec<&str> = [outcome, child("system-out"), child("system-err")]
                .into_iter()
                .flatten()
                .map(text)
                .filter(|t| !t.trim().is_empty())
                .collect();
            (!parts.is_empty()).then(|| tail(&parts.join("\n"), MAX_CASE_OUTPUT))
        }
        TestStatus::Passed | TestStatus::Skipped => None,
    };
    TestCase {
        suite,
        name: n.attribute("name").unwrap_or_default().to_owned(),
        classname: n.attribute("classname").map(str::to_owned),
        status,
        duration_ms: seconds(n),
        message,
        output,
    }
}

/// An element's text, CDATA included.
#[cfg(feature = "junit")]
fn text<'a>(n: roxmltree::Node<'a, '_>) -> &'a str {
    n.text().unwrap_or_default()
}

/// The last `max` bytes of `s`, on a character boundary.
#[cfg(feature = "junit")]
fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}

#[cfg(all(test, feature = "junit"))]
mod tests {
    use super::*;

    #[test]
    fn nextest() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" failures="1" errors="0" uuid="x" timestamp="2026-12-06T00:00:00Z" time="12.5">
    <testsuite name="metor-ci-types" tests="3" disabled="0" errors="0" failures="1">
        <testcase name="validate::ok" classname="metor-ci-types" timestamp="t" time="0.010">
        </testcase>
        <testcase name="validate::flaky" classname="metor-ci-types" time="0.200">
            <flakyFailure message="first try" type="test failure"><![CDATA[boom]]></flakyFailure>
        </testcase>
        <testcase name="validate::bad" classname="metor-ci-types" time="1.5">
            <failure message="assertion failed" type="test failure"><![CDATA[thread panicked at src/lib.rs:1]]></failure>
            <system-out>stdout here</system-out>
            <system-err>stderr here</system-err>
        </testcase>
    </testsuite>
    <testsuite name="metor-ci-server::artifacts" tests="1">
        <testcase name="db_roundtrip" classname="metor-ci-server::artifacts" time="3">
            <skipped/>
        </testcase>
    </testsuite>
</testsuites>"#;
        let r = TestReport::parse_junit(xml).unwrap();
        assert_eq!(
            r.counts,
            TestCounts {
                passed: 2,
                failed: 1,
                errored: 0,
                skipped: 1,
                duration_ms: Some(12_500)
            }
        );
        let bad = &r.cases[2];
        assert_eq!(bad.suite, "metor-ci-types");
        assert_eq!(bad.name, "validate::bad");
        assert_eq!(bad.duration_ms, Some(1500));
        assert_eq!(bad.message.as_deref(), Some("assertion failed"));
        assert_eq!(
            bad.output.as_deref(),
            Some("thread panicked at src/lib.rs:1\nstdout here\nstderr here")
        );
        assert_eq!(r.cases[1].status, TestStatus::Passed);
        assert_eq!(r.cases[1].output, None);
        assert_eq!(r.cases[3].suite, "metor-ci-server::artifacts");
    }

    #[test]
    fn pytest_single_suite_with_errors() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?><testsuites><testsuite name="pytest" errors="1" failures="0" skipped="1" tests="3" time="0.5"><testcase classname="tests.test_a" name="test_ok" time="0.001" /><testcase classname="tests.test_a" name="test_err" time="0.002"><error message="fixture 'db' not found">E fixture 'db' not found</error></testcase><testcase classname="tests.test_a" name="test_skip" time="0.000"><skipped type="pytest.skip" message="no network">skip</skipped></testcase></testsuite></testsuites>"#;
        let r = TestReport::parse_junit(xml).unwrap();
        assert_eq!(
            (r.counts.passed, r.counts.errored, r.counts.skipped),
            (1, 1, 1)
        );
        assert_eq!(r.counts.duration_ms, Some(500));
        assert_eq!(r.cases[1].classname.as_deref(), Some("tests.test_a"));
        assert_eq!(r.cases[2].message.as_deref(), Some("no network"));
        assert_eq!(r.cases[2].output, None);
    }

    #[test]
    fn surefire_root_suite() {
        let xml = r#"<testsuite name="com.example.AppTest" time="1,234.5" tests="1"><testcase name="works" classname="com.example.AppTest" time="0.1"/></testsuite>"#;
        let r = TestReport::parse_junit(xml).unwrap();
        assert_eq!(r.counts.duration_ms, Some(1_234_500));
        assert_eq!(r.cases[0].suite, "com.example.AppTest");
    }

    #[test]
    fn rejects_other_documents() {
        assert!(matches!(
            TestReport::parse_junit("<html/>"),
            Err(JunitError::Root(r)) if r == "html"
        ));
        assert!(matches!(
            TestReport::parse_junit("not xml"),
            Err(JunitError::Xml(_))
        ));
    }

    #[test]
    fn long_output_keeps_its_end() {
        let s = format!("{}é{}", "a".repeat(MAX_CASE_OUTPUT), "end");
        let t = tail(&s, MAX_CASE_OUTPUT);
        assert!(t.len() <= MAX_CASE_OUTPUT && t.ends_with("éend"));
        let t = tail(&s, 4);
        assert_eq!(t, "end");
    }
}
