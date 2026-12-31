//! Desktop input and observation on the same guest X display as VM Screen Viewer.
use async_trait::async_trait;
use nonoclaw_core::{Error, ImageSource, PermissionDecision, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    backend::{settings_for, vm_mode_for},
    ssh,
};
use crate::tool::{Tool, ToolCtx, ToolResult};

pub struct VmDesktopTool;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Screenshot,
    Move {
        x: u16,
        y: u16,
    },
    Click {
        x: u16,
        y: u16,
        button: Option<Button>,
    },
    Scroll {
        x: u16,
        y: u16,
        dy: i16,
    },
    Key {
        key: String,
    },
    Type {
        text: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Button {
    Left,
    Right,
    Double,
}

// Capture in memory, without placing screenshots in the shared project directory.
const CAPTURE: &str = r#"/usr/bin/python3 - <<'PY'
import base64, gi
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk
root = Gdk.get_default_root_window()
w, h = root.get_width(), root.get_height()
image = Gdk.pixbuf_get_from_window(root, 0, 0, w, h)
ok, data = image.save_to_bufferv("jpeg", ["quality"], ["88"])
if not ok:
    raise RuntimeError("desktop capture failed")
print(w, h)
print(base64.b64encode(data).decode("ascii"))
PY"#;

impl Action {
    fn command(&self) -> std::result::Result<String, &'static str> {
        let pointer = |x, y| {
            format!(
                "set -- $(xdotool getdisplaygeometry); \
                 [ {x} -lt \"$1\" ] && [ {y} -lt \"$2\" ] || {{ echo 'outside VM display'; exit 1; }}; \
                 xdotool mousemove {x} {y}"
            )
        };
        let cmd = match self {
            Self::Screenshot => CAPTURE.to_owned(),
            Self::Move { x, y } => pointer(x, y),
            Self::Click { x, y, button } => {
                let click = match button {
                    Some(Button::Double) => "--repeat 2 1",
                    Some(Button::Right) => "3",
                    Some(Button::Left) | None => "1",
                };
                format!("{} click {click}", pointer(x, y))
            }
            Self::Scroll { x, y, dy } => {
                if !(1..=20).contains(&dy.unsigned_abs()) {
                    return Err("dy must be 1 to 20 wheel steps, negative for up");
                }
                let wheel = if *dy > 0 { 5 } else { 4 };
                format!(
                    "{} click --repeat {} {wheel}",
                    pointer(x, y),
                    dy.unsigned_abs()
                )
            }
            Self::Key { key } => {
                if key.len() > 80
                    || key.split('+').any(|k| {
                        k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                {
                    return Err("expected one X key chord such as ctrl+l or Return");
                }
                format!("xdotool key --clearmodifiers {key}")
            }
            Self::Type { text } => {
                if text.is_empty() || text.len() > 4096 || text.contains('\0') {
                    return Err("text must be 1 to 4096 bytes without NUL");
                }
                let literal = text.replace('\'', "'\\''");
                format!(
                    "printf '%s' '{literal}' | xdotool type --clearmodifiers --delay 2 --file -"
                )
            }
        };
        Ok(format!("export DISPLAY=:99; {cmd}"))
    }
}

fn screenshot(output: &str) -> Result<ToolResult> {
    let invalid = || Error::Other("invalid VM desktop screenshot".into());
    let (size, data) = output.trim().split_once('\n').ok_or_else(invalid)?;
    let (w, h) = size.split_once(' ').ok_or_else(invalid)?;
    let w = w.parse::<u16>().map_err(|_| invalid())?;
    let h = h.parse::<u16>().map_err(|_| invalid())?;
    if !data.starts_with("/9j/")
        || data.len() > 6 * 1024 * 1024
        || !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    {
        return Err(invalid());
    }
    let mut result = ToolResult::ok(format!(
        "VM desktop {w}x{h} pixels. Use native coordinates from top left."
    ));
    result.desktop_frame = Some(ImageSource {
        kind: "base64".into(),
        media_type: "image/jpeg".into(),
        data: data.into(),
    });
    Ok(result)
}

#[async_trait]
impl Tool for VmDesktopTool {
    fn name(&self) -> &str {
        "VmDesktop"
    }
    fn prompt(&self) -> &str {
        "Computer Use on the project's VM desktop. Take a screenshot first, use its native pixel coordinates, then verify with a fresh screenshot. Use VmBrowser for web pages. If images are unavailable do not guess coordinates."
    }
    fn description(&self) -> &str {
        "View and control the VM desktop, including terminals and file managers."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","additionalProperties":false,"required":["type"],"properties":{
            "type":{"type":"string","enum":["screenshot","move","click","scroll","key","type"]},
            "x":{"type":"integer","minimum":0,"description":"move/click/scroll desktop x"},
            "y":{"type":"integer","minimum":0,"description":"move/click/scroll desktop y"},
            "button":{"type":"string","enum":["left","double","right"],"description":"click only, default left"},
            "dy":{"type":"integer","minimum":-20,"maximum":20,"description":"scroll wheel steps, positive down, negative up"},
            "key":{"type":"string","description":"key action, one chord such as ctrl+l or Return"},
            "text":{"type":"string","description":"type action, literal text into the focused window"}
        }})
    }
    fn is_read_only(&self, input: &Value) -> bool {
        input["type"] == "screenshot"
    }
    fn is_concurrency_safe(&self, _: &Value) -> bool {
        false
    }
    async fn check_permissions(&self, input: &Value, _: &ToolCtx<'_>) -> PermissionDecision {
        if self.is_read_only(input) {
            PermissionDecision::ask("share the VM screen with the model")
        } else {
            PermissionDecision::ask("control the VM keyboard and mouse")
        }
    }
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult> {
        if !vm_mode_for(ctx.cwd) {
            return Err(Error::Other("VmDesktop requires VM mode".into()));
        }
        let action: Action =
            serde_json::from_value(input).map_err(|e| Error::Other(e.to_string()))?;
        let command = action.command().map_err(|e| Error::Other(e.into()))?;
        let isolated = settings_for(ctx.cwd).workspace_mode.as_deref() == Some("isolated");
        let (inst, _transfer) = super::workspace::prepare(ctx.cwd, "default", isolated).await?;
        let (code, output) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            reply = ssh::exec(ctx.cwd,&inst,&command,20) => reply.map_err(Error::Other)?,
        };
        if code != 0 {
            return Err(Error::Other(format!(
                "VM desktop action failed ({code}): {}",
                output.chars().take(512).collect::<String>()
            )));
        }
        if matches!(action, Action::Screenshot) {
            screenshot(&output)
        } else {
            Ok(ToolResult::ok("VM desktop input sent."))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_malformed_input_before_ssh() {
        for input in [
            json!({"type":"click","x":-1,"y":0}),
            json!({"type":"move","x":4}),
            json!({"type":"type","text":"ok","vm":"other"}),
        ] {
            assert!(serde_json::from_value::<Action>(input).is_err());
        }
        assert!(Action::Key {
            key: "a exec sh".into()
        }
        .command()
        .is_err());
        assert!(Action::Scroll {
            x: 0,
            y: 0,
            dy: i16::MIN
        }
        .command()
        .is_err());
    }

    #[test]
    fn types_literal_text_and_checks_display_bounds() {
        let cmd = Action::Type {
            text: "--foo '$(id)".into(),
        }
        .command()
        .unwrap();
        assert!(cmd.contains(r#"printf '%s' '--foo '\''$(id)' | xdotool"#));
        let click = Action::Click {
            x: 32,
            y: 15,
            button: None,
        }
        .command()
        .unwrap();
        assert!(click.contains("getdisplaygeometry"));
        assert!(click.ends_with("mousemove 32 15 click 1"));
    }

    #[test]
    fn screenshot_payload_is_separate_from_text() {
        assert!(screenshot("1920 1080\nerror").is_err());
        let shot = screenshot("1920 1080\n/9j/2Q==\n").unwrap();
        assert!(shot.data.contains("1920x1080"));
        assert!(!shot.data.contains("/9j/"));
        assert!(shot.desktop_frame.is_some());
        assert!(!serde_json::to_string(&shot).unwrap().contains("/9j/"));
    }

    #[tokio::test]
    #[ignore = "requires an already running VM owned by NONOCLAW_TEST_PROJECT"]
    async fn screenshot_running_guest() {
        use crate::vm::backend::{guest_ready_for_project, load_instance};
        let cwd = std::path::PathBuf::from(std::env::var_os("NONOCLAW_TEST_PROJECT").unwrap());
        let inst = load_instance(&cwd, "default").expect("missing default instance");
        assert!(vm_mode_for(&cwd) && guest_ready_for_project(&cwd, &inst));
        let cmd = Action::Screenshot.command().unwrap();
        let (code, output) = ssh::exec(&cwd, &inst, &cmd, 20).await.unwrap();
        assert_eq!(code, 0);
        let shot = screenshot(&output).unwrap();
        let frame = shot.desktop_frame.expect("missing screenshot");
        assert_eq!(frame.media_type, "image/jpeg");
        assert!(frame.data.len() > 1024);
        println!("{}", shot.data);
    }
}
