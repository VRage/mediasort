use mediasort_application::ports::ReleaseParser;
use mediasort_domain::ReleaseInfo;

/// [`ReleaseParser`] port backed by `mediasort-parser`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReleaseNameParser;

impl ReleaseParser for ReleaseNameParser {
    fn parse(&self, file_name: &str) -> ReleaseInfo {
        mediasort_parser::parse_release(file_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegates_to_parser() {
        let r = ReleaseNameParser.parse("Dark.S01E02.mkv");
        assert_eq!(r.title, "Dark");
        assert_eq!(r.episode(), Some(2));
    }
}
