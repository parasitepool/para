use super::*;

pub(crate) const MAX_REFERRER_LEN: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Referrer(String);

impl Referrer {
    pub(crate) fn parse(referrer: &str) -> RouterResult<Option<Self>> {
        if referrer.len() > MAX_REFERRER_LEN {
            return Err(RouterError::ReferrerTooLong {
                max: MAX_REFERRER_LEN,
            });
        }

        let referrer = referrer.trim_ascii();

        if referrer.is_empty() {
            return Ok(None);
        }

        if !referrer
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(RouterError::InvalidReferrer);
        }

        Ok(Some(Self(referrer.to_string())))
    }

    pub(crate) fn from_raw(value: String) -> Self {
        Self(value)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for Referrer {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cases() {
        #[track_caller]
        fn ok(input: &str, expected: Option<&str>) {
            let parsed = Referrer::parse(input).unwrap();
            assert_eq!(
                parsed.as_ref().map(Referrer::as_str),
                expected,
                "input: {input:?}",
            );
        }

        #[track_caller]
        fn too_long(input: &str) {
            assert!(
                matches!(
                    Referrer::parse(input),
                    Err(RouterError::ReferrerTooLong {
                        max: MAX_REFERRER_LEN
                    })
                ),
                "expected ReferrerTooLong for {input:?}",
            );
        }

        #[track_caller]
        fn invalid(input: &str) {
            assert!(
                matches!(Referrer::parse(input), Err(RouterError::InvalidReferrer)),
                "expected InvalidReferrer for {input:?}",
            );
        }

        let max = "a".repeat(MAX_REFERRER_LEN);

        ok("", None);
        ok("   \t\r\n  ", None);
        ok("foo", Some("foo"));
        ok("  foo  ", Some("foo"));
        ok("foo_bar-1", Some("foo_bar-1"));
        ok(
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"),
        );
        ok("P-FOO_123", Some("P-FOO_123"));
        ok(&max, Some(&max));

        too_long(&"a".repeat(MAX_REFERRER_LEN + 1));
        too_long(&" ".repeat(MAX_REFERRER_LEN + 1));
        too_long(&format!("  {max}  "));

        invalid("foo.bar");
        invalid("a/b");
        invalid("foo%20bar");
        invalid("foo bar");
        invalid("foo\tbar");
        invalid("foo\nbar");
        invalid("foo\x00bar");
        invalid("foo\x0b");
        invalid("foo\x7fbar");
        invalid("\u{00A0}foo");
        invalid("\u{3000}");
        invalid("café");
    }
}
