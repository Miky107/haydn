//! The network port for Git catalogs and the checks on what reaches it.

use super::{Catalog, Origin, Snapshot};
use crate::Result;

/// The network port for Git catalogs.
pub trait CatalogFetcher {
    /// The files of URL at REFERENCE, and the commit REFERENCE resolved to.
    fn fetch(&self, url: &str, reference: &str) -> Result<Fetched>;
}

pub struct Fetched {
    pub commit: String,
    pub snapshot: Snapshot,
}

/// Open the catalog at URL and REFERENCE, recording the resolved commit.
pub fn fetch(fetcher: &dyn CatalogFetcher, url: &str, reference: &str) -> Result<Catalog> {
    validate_url(url)?;
    validate_reference(reference)?;
    let fetched = fetcher.fetch(url, reference)?;
    let commit = fetched.commit;
    if !is_object(&commit) {
        return Err("fetch returned an invalid commit identity".into());
    }
    let pinned = is_object(reference);
    if pinned && commit != reference.to_ascii_lowercase() {
        return Err("fetched commit differs from the pinned commit".into());
    }
    let origin = Origin::Git {
        url: url.to_owned(),
        reference: reference.to_owned(),
        commit,
        pinned,
    };
    Catalog::open(origin, fetched.snapshot)
}

pub fn is_object(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Accept `https://`, `ssh://`, `file://` and scp-like `host:path` URLs;
/// reject Git transport helpers and credentials embedded in the URL.
pub fn validate_url(url: &str) -> Result<()> {
    let invalid = || -> Result<()> { Err(format!("unsupported catalog URL {url:?}").into()) };
    if url.is_empty()
        || url.len() > 2048
        || url.starts_with('-')
        || url.contains("::")
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return invalid();
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or("");
        return match scheme {
            "https" if !authority.contains('@') && !authority.is_empty() => Ok(()),
            "ssh"
                if !authority.contains(':')
                    || authority
                        .rsplit(':')
                        .next()
                        .is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit())) =>
            {
                Ok(())
            }
            "file" if rest.starts_with('/') => Ok(()),
            _ => invalid(),
        };
    }
    match url.split_once(':') {
        Some((host, path)) if !host.is_empty() && !host.contains('/') && !path.is_empty() => Ok(()),
        _ => invalid(),
    }
}

pub fn validate_reference(reference: &str) -> Result<()> {
    if reference.is_empty()
        || reference.len() > 256
        || reference.starts_with('-')
        || reference.contains("..")
        || reference.contains("@{")
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || ":^~?*[\\".contains(c))
    {
        return Err(format!("invalid catalog reference {reference:?}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::INDEX;

    fn snapshot() -> Snapshot {
        let mut snapshot = Snapshot::default();
        let index = "schema_version = 1\nname = \"team\"\n";
        snapshot.insert(INDEX, index.as_bytes().to_vec()).unwrap();
        snapshot
    }

    struct Fixed(&'static str);

    impl CatalogFetcher for Fixed {
        fn fetch(&self, _: &str, _: &str) -> Result<Fetched> {
            Ok(Fetched {
                commit: self.0.into(),
                snapshot: snapshot(),
            })
        }
    }

    #[test]
    fn fetch_records_the_resolved_commit() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let catalog = fetch(&Fixed(commit), "file:///catalog", "main").unwrap();
        assert_eq!(
            catalog.origin,
            Origin::Git {
                url: "file:///catalog".into(),
                reference: "main".into(),
                commit: commit.into(),
                pinned: false,
            }
        );
        let pinned = fetch(&Fixed(commit), "file:///catalog", commit).unwrap();
        assert!(matches!(pinned.origin, Origin::Git { pinned: true, .. }));
        let other = "1123456789abcdef0123456789abcdef01234567";
        assert!(fetch(&Fixed(commit), "file:///catalog", other).is_err());
    }

    #[test]
    fn urls_and_references_are_restricted() {
        for url in [
            "https://example.com/team/catalog.git",
            "ssh://git@example.com:22/team/catalog.git",
            "git@example.com:team/catalog.git",
            "file:///srv/catalog",
        ] {
            assert!(validate_url(url).is_ok(), "{url}");
        }
        for url in [
            "ext::sh -c touch% /tmp/x",
            "-uhttps://example.com",
            "https://user:token@example.com/catalog",
            "http://example.com/catalog",
            "file://relative",
            "/srv/catalog",
        ] {
            assert!(validate_url(url).is_err(), "{url}");
        }
        for reference in [
            "main",
            "refs/tags/v1",
            "0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(validate_reference(reference).is_ok(), "{reference}");
        }
        for reference in ["", "-x", "a..b", "main^", "HEAD@{1}", "a b"] {
            assert!(validate_reference(reference).is_err(), "{reference}");
        }
    }
}
