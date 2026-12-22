//! Permissions for smart HTTP after the broker has matched the exact repository.
#[derive(Clone, Debug)]
pub(super) enum Grant {
    Read,
    Push {
        first: bool,
        branch: String,
        sha: String,
        ancestor: Option<String>,
    },
}

pub(super) fn authorize(
    grant: &Grant,
    method: &str,
    suffix: &str,
    body: &[u8],
) -> Option<&'static str> {
    match (method, suffix) {
        ("GET", "/info/refs?service=git-upload-pack") if body.is_empty() => Some("git-upload-pack"),
        ("POST", "/git-upload-pack") => Some("git-upload-pack"),
        ("GET", "/info/refs?service=git-receive-pack")
            if body.is_empty() && matches!(grant, Grant::Push { .. }) =>
        {
            Some("git-receive-pack")
        }
        ("POST", "/git-receive-pack") => {
            let Grant::Push {
                first,
                branch,
                sha,
                ancestor,
            } = grant
            else {
                return None;
            };
            let (old, new) = update(body, branch)?;
            if new != sha || (*first && ancestor.is_some()) {
                return None;
            }
            if old
                != ancestor
                    .as_deref()
                    .unwrap_or("0000000000000000000000000000000000000000")
            {
                return None;
            }
            Some("git-receive-pack")
        }
        _ => None,
    }
}

// One pkt-line, a flush, then an opaque pack. No additional refs, push
// certificates, shallow lines or push options can extend the approved action.
pub(super) fn update<'a>(body: &'a [u8], branch: &str) -> Option<(&'a str, &'a str)> {
    let header = body.get(..4)?;
    if !header.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let len = usize::from_str_radix(std::str::from_utf8(header).ok()?, 16).ok()?;
    let line = std::str::from_utf8(body.get(4..len)?).ok()?;
    let pack = body.get(len..)?.strip_prefix(b"0000")?;
    if !pack.is_empty() && !pack.starts_with(b"PACK") {
        return None;
    }
    let line = line.strip_suffix('\n').unwrap_or(line);
    let (command, caps) = line.split_once('\0').unwrap_or((line, ""));
    for cap in caps.split(' ').filter(|c| !c.is_empty()) {
        if !matches!(
            cap,
            "report-status"
                | "report-status-v2"
                | "side-band-64k"
                | "quiet"
                | "atomic"
                | "object-format=sha1"
                | "ofs-delta"
                | "no-thin"
        ) && !(cap.starts_with("agent=") && cap.bytes().all(|b| b.is_ascii_graphic()))
        {
            return None;
        }
    }
    let (old, rest) = command.split_once(' ')?;
    let (new, target) = rest.split_once(' ')?;
    let valid_oid = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_oid(old)
        || !valid_oid(new)
        || new.bytes().all(|b| b == b'0')
        || branch.is_empty()
        || branch.bytes().any(|b| b.is_ascii_control() || b == b' ')
        || target.strip_prefix("refs/heads/")? != branch
    {
        return None;
    }
    Some((old, new))
}

// Verify a chain of raw Git commit objects independently of guest Git.
// The receive-pack old ID is then checked atomically by the remote.
pub(super) fn proves_ancestry(mut data: &[u8], head: &str, old: &str) -> bool {
    use sha1::{Digest, Sha1};
    if old.len() != 40 || !old.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let mut expected = head.as_bytes();
    while !data.is_empty() {
        let Some(size) = data.get(..4) else {
            return false;
        };
        let n = u32::from_be_bytes(size.try_into().unwrap()) as usize;
        let Some(commit) = data[4..].get(..n) else {
            return false;
        };
        data = &data[4 + n..];
        let mut hash = Sha1::new();
        hash.update(format!("commit {n}\0"));
        hash.update(commit);
        if format!("{:x}", hash.finalize()).as_bytes() != expected {
            return false;
        }
        let mut lines = commit.split(|b| *b == b'\n');
        if !lines.next().is_some_and(|line| line.starts_with(b"tree ")) {
            return false;
        }
        let Some(next) = data.get(..40) else {
            return false;
        };
        if !lines
            .map_while(|line| line.strip_prefix(b"parent "))
            .any(|p| p == next)
        {
            return false;
        }
        expected = next;
        data = &data[40..];
    }
    expected == old.as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "ad2c624cfd0de144a91398dcf3aed3b151513784";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn ancestry_requires_matching_commit_and_real_parent() {
        use sha1::{Digest, Sha1};
        let commit = format!("tree {ZERO}\nparent {SHA}\n\nparent {ZERO}\n");
        let head = format!(
            "{:x}",
            Sha1::digest(format!("commit {}\0{commit}", commit.len()))
        );
        let mut proof = (commit.len() as u32).to_be_bytes().to_vec();
        proof.extend(commit.as_bytes());
        proof.extend(SHA.as_bytes());
        assert!(proves_ancestry(&proof, &head, SHA));
        assert!(!proves_ancestry(&proof, ZERO, SHA));
        proof.truncate(proof.len() - 40);
        proof.extend(ZERO.as_bytes());
        assert!(!proves_ancestry(&proof, &head, ZERO));
        assert!(!proves_ancestry(&proof[..3], &head, SHA));
    }

    fn grant() -> Grant {
        Grant::Push {
            first: false,
            branch: "test".into(),
            sha: SHA.into(),
            ancestor: None,
        }
    }

    fn packet(oid: &str, target: &str, caps: &str) -> String {
        let line = format!("{ZERO} {oid} {target}\0 {caps}");
        format!("{:04x}{line}", line.len() + 4)
    }

    #[test]
    fn discovery_and_fetch_are_exact_routes() {
        let discover = "/info/refs?service=git-upload-pack";
        let advertise = "/info/refs?service=git-receive-pack";
        assert_eq!(
            authorize(&Grant::Read, "GET", discover, b""),
            Some("git-upload-pack")
        );
        assert_eq!(
            authorize(&Grant::Read, "POST", "/git-upload-pack", b"0000"),
            Some("git-upload-pack")
        );
        assert_eq!(authorize(&Grant::Read, "GET", advertise, b""), None);
        assert_eq!(
            authorize(&grant(), "GET", advertise, b""),
            Some("git-receive-pack")
        );
        assert_eq!(authorize(&grant(), "GET", advertise, b"body"), None);
        assert_eq!(
            authorize(
                &grant(),
                "GET",
                "/info/refs?service=git-upload-pack&other",
                b""
            ),
            None
        );
        assert_eq!(
            authorize(&grant(), "POST", "/../other.git/git-receive-pack", b""),
            None
        );
    }

    #[test]
    fn only_the_approved_update_can_be_sent() {
        let post = |grant: &Grant, body: &[u8]| authorize(grant, "POST", "/git-receive-pack", body);
        let line = packet(
            SHA,
            "refs/heads/test",
            "report-status-v2 side-band-64k quiet object-format=sha1 agent=git/2.53.0-Linux",
        );
        let body = format!("{line}0000PACK\0\0\0\x02");
        assert_eq!(post(&grant(), body.as_bytes()), Some("git-receive-pack"));
        assert_eq!(post(&Grant::Read, body.as_bytes()), None);
        let update = body.replacen(ZERO, &"b".repeat(40), 1);
        assert_eq!(post(&grant(), update.as_bytes()), None);
        let approved = Grant::Push {
            first: false,
            branch: "test".into(),
            sha: SHA.into(),
            ancestor: Some("b".repeat(40)),
        };
        assert!(post(&approved, update.as_bytes()).is_some());
        assert!(post(&approved, body.as_bytes()).is_none());
        assert!(post(
            &approved,
            update.replace(&"b".repeat(40), &"c".repeat(40)).as_bytes()
        )
        .is_none());
        for bad in [
            packet(SHA, "refs/heads/main", "report-status"),
            packet(SHA, "refs/tags/test", "report-status"),
            packet(ZERO, "refs/heads/test", "report-status"),
            packet(&"a".repeat(40), "refs/heads/test", "report-status"),
            packet(SHA, "refs/heads/test", "report-status push-options"),
            format!("{line}{line}"),
            format!("{line}00000008test"),
            "ffff".to_owned(),
            "0000".to_owned(),
        ] {
            assert_eq!(post(&grant(), format!("{bad}0000PACK").as_bytes()), None);
        }
    }
}
