//! T3 Code's repository lookup: `owner/repo` on a picked host becomes the address to clone.

use crate::publish::{PublishHost, publish_server};
use crate::{Error, RepoId, Result, default_branch_of, parse_clone_url};

/// The address to clone `name` of `to` from. The host is asked for the repository first, so a
/// wrong name is said here and not by git. A full address is taken as typed. It runs the
/// host's program, so not on the UI thread.
///
/// # Errors
/// For a name the host can't take, a host that isn't set up, and a repository it doesn't show.
pub fn lookup_repository(to: PublishHost, name: &str) -> Result<String> {
    let name = name.trim();
    if name.contains("://") || (name.contains('@') && name.contains(':')) {
        return parse_clone_url(name);
    }
    if to == PublishHost::GitHub && name.ends_with('/') {
        return Err(Error::InvalidInput(
            "Enter the full owner/repository name.".into(),
        ));
    }
    let name = name.strip_suffix(".git").unwrap_or(name);
    to.check(name)?;
    let server = publish_server(to)?;
    let name = match to == PublishHost::GitHub && !name.contains('/') {
        true => format!("{}/{name}", github_login(&server)?),
        false => name.to_owned(),
    };
    let (repo, url) = place(to, &server, &name)?;
    default_branch_of(&std::env::temp_dir(), &repo)?;
    Ok(url)
}

/// The account a repository named without an owner belongs to.
fn github_login(server: &str) -> Result<String> {
    crate::gh_logins()?
        .unwrap_or_default()
        .into_iter()
        .find(|login| login.active && login.host.eq_ignore_ascii_case(server))
        .map(|login| login.login)
        .ok_or_else(|| Error::InvalidInput("Enter the full owner/repository name.".into()))
}

/// Where `name` is on `server`, and what git clones it from: HTTPS or SSH as T3 Code picks
/// for the host.
fn place(to: PublishHost, server: &str, name: &str) -> Result<(RepoId, String)> {
    let (domain, below) = server.split_once('/').unwrap_or((server, ""));
    let repo = |domain: &str, path: String| RepoId {
        host: to.host(),
        domain: domain.to_owned(),
        path,
    };
    let below_path = |below: &str| match below {
        "" => name.to_owned(),
        below => format!("{below}/{name}"),
    };
    let https = format!("https://{server}/{name}.git");
    Ok(match to {
        PublishHost::GitHub | PublishHost::CursorOrigin => (repo(server, name.into()), https),
        PublishHost::Forgejo => (repo(domain, below_path(below)), https),
        // A port or a sub-path can't be written in the short SSH form.
        PublishHost::GitLab if server.contains(['/', ':']) => (repo(domain, name.into()), https),
        PublishHost::GitLab | PublishHost::Bitbucket => (
            repo(server, name.into()),
            format!("git@{server}:{name}.git"),
        ),
        PublishHost::BitbucketDataCenter => {
            // shortcut: HTTPS, as the server's SSH port is only in its own answer.
            let (project, slug) = name.split_once('/').unwrap_or((name, ""));
            let url = format!(
                "https://{server}/scm/{}/{slug}.git",
                project.to_ascii_lowercase()
            );
            (repo(domain, name.into()), url)
        }
        PublishHost::AzureDevOps => {
            let name = name.replace(' ', "%20");
            let (project, repository) = name.split_once('/').unwrap_or((&name, ""));
            let plain = |part: &str| part.replace("%20", " ");
            let spaced = format!("{}/{}", plain(project), plain(repository));
            match domain {
                "dev.azure.com" => (
                    repo(domain, format!("{below}/{spaced}")),
                    format!("git@ssh.dev.azure.com:v3/{below}/{project}/{repository}"),
                ),
                _ => (
                    repo(domain, spaced),
                    format!("https://{domain}/{project}/_git/{repository}"),
                ),
            }
        }
        PublishHost::GitCafe => (
            repo(server, name.into()),
            format!("ssh@{server}:{name}.git"),
        ),
        PublishHost::TanStackSource => (
            repo(server, name.into()),
            format!("https://{server}/@{name}.git"),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_host_is_cloned_from_its_own_address() {
        let url = |to, server, name| place(to, server, name).unwrap().1;
        let cases = [
            (
                PublishHost::GitHub,
                "github.com",
                "me/harbor",
                "https://github.com/me/harbor.git",
            ),
            (
                PublishHost::GitLab,
                "gitlab.com",
                "g/s/harbor",
                "git@gitlab.com:g/s/harbor.git",
            ),
            (
                PublishHost::GitLab,
                "lab.example:8443",
                "g/harbor",
                "https://lab.example:8443/g/harbor.git",
            ),
            (
                PublishHost::Bitbucket,
                "bitbucket.org",
                "w/harbor",
                "git@bitbucket.org:w/harbor.git",
            ),
            (
                PublishHost::BitbucketDataCenter,
                "bb.example",
                "KEY/harbor",
                "https://bb.example/scm/key/harbor.git",
            ),
            (
                PublishHost::AzureDevOps,
                "dev.azure.com/org",
                "My Project/harbor",
                "git@ssh.dev.azure.com:v3/org/My%20Project/harbor",
            ),
            (
                PublishHost::GitCafe,
                "git.cafe",
                "me/harbor",
                "ssh@git.cafe:me/harbor.git",
            ),
            (
                PublishHost::TanStackSource,
                "source.tanstack.com",
                "me/harbor",
                "https://source.tanstack.com/@me/harbor.git",
            ),
        ];
        for (to, server, name, want) in cases {
            assert_eq!(url(to, server, name), want);
            assert_eq!(parse_clone_url(want).unwrap(), want);
        }
        let (repo, _) = place(PublishHost::AzureDevOps, "dev.azure.com/org", "P/harbor").unwrap();
        assert_eq!(repo.path, "org/P/harbor");
    }

    #[cfg(unix)]
    #[test]
    fn owner_repo_is_looked_up_before_it_is_cloned() {
        let gh = r#"[ "$1" = auth ] && echo '{"hosts":{"github.com":[{"host":"github.com","login":"me","state":"success","active":true}]}}' && exit 0
case "$4" in
  repos/me/harbor) echo '{"default_branch":"main"}';;
  *) echo 'gh: Not Found (HTTP 404)' >&2; exit 1;;
esac"#;
        let name = "clone_lookup::tests::owner_repo_is_looked_up_before_it_is_cloned";
        if crate::fake_server::in_child(name, &[("gh", gh)]).is_none() {
            return;
        }
        let look = |name: &str| lookup_repository(PublishHost::GitHub, name);
        let url = "https://github.com/me/harbor.git";
        assert_eq!(look("me/harbor").unwrap(), url);
        assert_eq!(look("harbor").unwrap(), url);
        assert_eq!(
            look("git@code.example:a/b.git").unwrap(),
            "git@code.example:a/b.git"
        );
        assert!(
            look("me/gone")
                .unwrap_err()
                .to_string()
                .contains("Not Found")
        );
        assert!(
            look("me/")
                .unwrap_err()
                .to_string()
                .contains("full owner/repository")
        );
        assert!(look("-x/y").is_err());
    }
}
