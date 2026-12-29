//! Config repository source given to `setup --config` (contract items 6-7):
//! `OWNER/REPO`, an HTTPS URL, an SSH URL, or a `file://` URL.

/// How the source is reached; drives the repository-access stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// `https://github.com/...` (or `OWNER/REPO` shorthand).
    GithubHttps,
    /// `git@github.com:...` or `ssh://git@github.com/...`.
    GithubSsh,
    /// HTTPS on another host.
    OtherHttps,
    /// SSH on another host.
    OtherSsh,
    /// `file://` URL; never probed.
    File,
}

/// A normalized config repository source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSource {
    /// Clone URL (`OWNER/REPO` expanded to a GitHub HTTPS URL), keeping any
    /// `?ref=` suffix for display and identity matching; git operations use
    /// [`ConfigSource::base_url`] plus [`ConfigSource::ref_name`].
    pub url: String,
    /// Transport class of [`ConfigSource::url`].
    pub kind: SourceKind,
    /// Ref named by `?ref=` in the source, when present.
    pub ref_name: Option<String>,
}

impl ConfigSource {
    /// Parse and normalize user input. `Err` is a user-facing message.
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        let bad = || {
            format!(
                "\"{input}\" is not a config source; use OWNER/REPO, an https:// URL, \
                 an SSH URL (git@host:OWNER/REPO.git), or a file:// URL, optionally with ?ref=<branch>"
            )
        };
        if input.is_empty() {
            return Err(bad());
        }
        let (base, ref_name) = match input.split_once('?') {
            Some((base, query)) => {
                let Some(value) = query.strip_prefix("ref=") else {
                    return Err(format!(
                        "\"{input}\" has an unsupported query; only ?ref=<branch> is supported"
                    ));
                };
                if value.contains('%') {
                    return Err(format!(
                        "\"{input}\" percent-encodes its ref; use the branch name directly, \
                         for example ?ref=feature/one"
                    ));
                }
                if value.is_empty()
                    || value.contains('?')
                    || value.contains('&')
                    || value.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(format!(
                        "\"{input}\" has an invalid ref; use a branch name without spaces"
                    ));
                }
                (base, Some(value.to_string()))
            }
            None => (input, None),
        };
        if base.is_empty() {
            return Err(bad());
        }
        let url = if let Some(ref_name) = &ref_name {
            format!("{base}?ref={ref_name}")
        } else {
            base.to_string()
        };
        if let Some(rest) = base.strip_prefix("file://") {
            if rest.is_empty() {
                return Err(bad());
            }
            return Ok(Self {
                url,
                kind: SourceKind::File,
                ref_name,
            });
        }
        if base.starts_with("https://") {
            let kind = if github_slug(base).is_some() {
                SourceKind::GithubHttps
            } else {
                SourceKind::OtherHttps
            };
            return Ok(Self {
                url,
                kind,
                ref_name,
            });
        }
        if base.starts_with("git@") || base.starts_with("ssh://") {
            let kind = if github_slug(base).is_some() {
                SourceKind::GithubSsh
            } else {
                SourceKind::OtherSsh
            };
            return Ok(Self {
                url,
                kind,
                ref_name,
            });
        }
        if is_owner_repo(base) {
            return Ok(Self {
                url: match &ref_name {
                    Some(ref_name) => {
                        format!("https://github.com/{base}.git?ref={ref_name}")
                    }
                    None => format!("https://github.com/{base}.git"),
                },
                kind: SourceKind::GithubHttps,
                ref_name,
            });
        }
        Err(bad())
    }

    /// Clone/probe URL without the `?ref=` suffix. Git operations take the
    /// ref separately (`git clone --branch <ref>`) or probe the repository.
    pub fn base_url(&self) -> &str {
        self.url.split_once('?').map_or(&self.url, |(base, _)| base)
    }

    /// Whether `origin` (a checkout's `remote get-url origin`) names the same
    /// repository. GitHub HTTPS and SSH forms compare by `owner/repo`,
    /// case-insensitive, ignoring a trailing `.git`.
    pub fn matches_origin(&self, origin: &str) -> bool {
        identity(&self.url) == identity(origin.trim())
    }
}

fn is_owner_repo(input: &str) -> bool {
    let Some((owner, repo)) = input.split_once('/') else {
        return false;
    };
    let ok = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    ok(owner) && ok(repo)
}

/// Lowercased `owner/repo` for GitHub HTTPS and SSH URLs.
fn github_slug(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let path = [
        "https://github.com/",
        "ssh://git@github.com/",
        "git@github.com:",
    ]
    .iter()
    .find_map(|prefix| lower.strip_prefix(prefix))?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    is_owner_repo(path).then(|| path.to_string())
}

/// Comparison key: GitHub slug when available, else the URL without a
/// trailing slash, `.git`, or `file://` prefix.
fn identity(url: &str) -> String {
    let url = url.split_once('?').map_or(url, |(base, _)| base);
    if let Some(slug) = github_slug(url) {
        return format!("github.com/{slug}");
    }
    let url = url.strip_prefix("file://").unwrap_or(url);
    let url = url.trim_end_matches('/');
    url.strip_suffix(".git").unwrap_or(url).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> ConfigSource {
        ConfigSource::parse(input).expect(input)
    }

    #[test]
    fn owner_repo_expands_to_github_https() {
        let s = parse("OWNER/REPO");
        assert_eq!(s.url, "https://github.com/OWNER/REPO.git");
        assert_eq!(s.kind, SourceKind::GithubHttps);
        assert_eq!(parse("my-org/my.config_repo").kind, SourceKind::GithubHttps);
    }

    #[test]
    fn https_urls_keep_their_form() {
        for url in [
            "https://github.com/OWNER/REPO.git",
            "https://github.com/OWNER/REPO",
        ] {
            let s = parse(url);
            assert_eq!(s.url, url);
            assert_eq!(s.kind, SourceKind::GithubHttps);
        }
        assert_eq!(
            parse("https://git.example.com/o/r.git").kind,
            SourceKind::OtherHttps
        );
    }

    #[test]
    fn ssh_urls_are_classified() {
        assert_eq!(
            parse("git@github.com:OWNER/REPO.git").kind,
            SourceKind::GithubSsh
        );
        assert_eq!(
            parse("ssh://git@github.com/OWNER/REPO").kind,
            SourceKind::GithubSsh
        );
        assert_eq!(
            parse("git@git.example.com:o/r.git").kind,
            SourceKind::OtherSsh
        );
    }

    #[test]
    fn file_urls_are_never_probed() {
        let s = parse("file:///tmp/config-repo");
        assert_eq!(s.url, "file:///tmp/config-repo");
        assert_eq!(s.kind, SourceKind::File);
    }

    #[test]
    fn invalid_sources_are_rejected() {
        for bad in [
            "",
            "   ",
            "OWNER",
            "a/b/c",
            "/abs/path",
            "http://github.com/o/r",
            "file://",
            "o/r r",
            "o:r",
        ] {
            assert!(
                ConfigSource::parse(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn ref_query_is_kept_for_mise_and_ignored_for_origin_matching() {
        let s = parse("OWNER/REPO?ref=laptop");
        assert_eq!(s.url, "https://github.com/OWNER/REPO.git?ref=laptop");
        assert_eq!(s.base_url(), "https://github.com/OWNER/REPO.git");
        assert_eq!(s.ref_name.as_deref(), Some("laptop"));
        assert!(s.matches_origin("git@github.com:owner/repo.git"));
        let url = parse("https://github.com/OWNER/REPO?ref=feature/one");
        assert_eq!(url.url, "https://github.com/OWNER/REPO?ref=feature/one");
        assert_eq!(url.ref_name.as_deref(), Some("feature/one"));
        assert!(
            ConfigSource::parse("https://github.com/OWNER/REPO?ref=feature%2Fone").is_err(),
            "percent-encoded refs are rejected instead of passed undecoded to git"
        );
        assert!(ConfigSource::parse("OWNER/REPO?other=1").is_err());
        assert!(ConfigSource::parse("OWNER/REPO?ref=").is_err());
        assert!(ConfigSource::parse("OWNER/REPO?ref=a b").is_err());
    }

    #[test]
    fn github_forms_match_ignoring_case_and_dot_git() {
        let s = parse("Owner/Repo");
        for origin in [
            "https://github.com/owner/repo",
            "https://github.com/OWNER/REPO.git",
            "git@github.com:owner/repo.git",
            "git@github.com:Owner/Repo",
            "ssh://git@github.com/owner/repo.git",
            "https://github.com/owner/repo/\n",
        ] {
            assert!(s.matches_origin(origin), "{origin:?} must match");
        }
        for origin in [
            "https://github.com/owner/other",
            "https://github.com/other/repo",
            "https://gitlab.com/owner/repo",
            "",
        ] {
            assert!(!s.matches_origin(origin), "{origin:?} must not match");
        }
    }

    #[test]
    fn ssh_source_matches_https_origin() {
        assert!(parse("git@github.com:o/r.git").matches_origin("https://github.com/O/R"));
    }

    #[test]
    fn non_github_origins_compare_by_url() {
        let s = parse("https://git.example.com/o/r.git");
        assert!(s.matches_origin("https://git.example.com/o/r"));
        assert!(!s.matches_origin("https://git.example.com/o/x"));
        let f = parse("file:///tmp/repo");
        assert!(f.matches_origin("/tmp/repo"));
        assert!(f.matches_origin("file:///tmp/repo/"));
    }
}
