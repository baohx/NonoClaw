//! Permissions for smart HTTP after the broker has matched the exact repository.
#[derive(Clone, Debug)]
pub(super) enum Grant {
    Read,
    Push { branch: String, sha: String },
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
            let Grant::Push { branch, sha } = grant else {
                return None;
            };
            check_update(body, branch, sha)?;
            Some("git-receive-pack")
        }
        _ => None,
    }
}

// One pkt-line, a flush, then an opaque pack. No additional refs, push
// certificates, shallow lines or push options can extend the approved action.
fn check_update(body: &[u8], branch: &str, sha: &str) -> Option<()> {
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
        || new != sha
        || new.bytes().all(|b| b == b'0')
        || branch.is_empty()
        || branch.bytes().any(|b| b.is_ascii_control() || b == b' ')
        || target.strip_prefix("refs/heads/")? != branch
    {
        return None;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "ad2c624cfd0de144a91398dcf3aed3b151513784";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn grant() -> Grant {
        Grant::Push {
            branch: "test".into(),
            sha: SHA.into(),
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
