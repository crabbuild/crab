//! An author's live view shares the command slot but never enters model history.
use super::{
    command::{COMMAND, Intent},
    *,
};
use base64::{Engine, engine::general_purpose::STANDARD};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PreviewAction {
    Open {
        path: String,
        workspace_revision: u32,
    },
    Click {
        step: u8,
        x: u16,
        y: u16,
    },
    Close,
}

pub(crate) fn preview_path(path: &str) -> bool {
    path.len() <= 512
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
        && path.rsplit_once('.').is_some_and(|(_, ext)| {
            ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
        })
}

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Browser {
    pub path: String,
    pub step: u8,
    pub point: Option<(u16, u16)>,
    pub delivered: bool,
    pub jpeg: Option<String>,
    pub alive_until: i64,
}

// Chromium emits baseline JPEG. Bound decoded dimensions as well as wire
// bytes before handing a guest's image to the reviewer's browser.
fn viewport(bytes: &[u8]) -> bool {
    let Some(mut data) = bytes
        .strip_prefix(&[0xff, 0xd8])
        .and_then(|b| b.strip_suffix(&[0xff, 0xd9]))
    else {
        return false;
    };
    while let [0xff, kind, hi, lo, rest @ ..] = data {
        let len = u16::from_be_bytes([*hi, *lo]) as usize;
        if len < 2 || len - 2 > rest.len() {
            return false;
        }
        match kind {
            0xc0 => return len == 17 && rest.starts_with(&[8, 1, 224, 3, 0, 3]),
            0xe0..=0xef | 0xdb | 0xc4 => data = &rest[len - 2..],
            _ => return false,
        }
    }
    false
}

impl Browser {
    pub fn click(&self) -> Option<(u8, u16, u16)> {
        self.point
            .filter(|_| !self.delivered)
            .map(|(x, y)| (self.step, x, y))
    }

    pub fn observe(&mut self, page: &Value, now: i64) -> Result<()> {
        let frame = &page["frame"];
        let time = frame["time"].as_i64().ok_or(Error::RequestConflict)?;
        if time > now + 1000 || time < now - 12000 {
            return Err(Error::Expired);
        }
        self.alive_until = time + 12000;
        // An earlier heartbeat can be in flight when the next click commits.
        if let Some(jpeg) = frame.get("jpeg") {
            let text = jpeg
                .as_str()
                .filter(|s| s.len() <= 32768)
                .ok_or(Error::RequestConflict)?;
            if frame["step"] != self.step || !STANDARD.decode(text).is_ok_and(|b| viewport(&b)) {
                return Err(Error::RequestConflict);
            }
            self.jpeg = Some(text.to_owned());
        }
        Ok(())
    }
}

pub(super) fn control(
    ctx: &Transaction<'_>,
    log: &mut Journal,
    id: Uuid,
    action: PreviewAction,
) -> Result<bool> {
    if id.is_nil()
        || !state(ctx)?
            .and_then(|s| s.turn)
            .is_some_and(|t| t.ask.develop)
    {
        return Ok(false);
    }
    let current = ctx.document::<Intent>(COMMAND)?;
    if let PreviewAction::Open {
        path,
        workspace_revision,
    } = action
    {
        if let Some(active) = current {
            return Ok(active.attempt == id
                && active.revision == workspace_revision
                && active.result.is_none()
                && active.deadline > ctx.now_ms()
                && active.preview.is_some_and(|p| p.path == path));
        }
        if log.previews.len() >= 3 || log.previews.contains(&id) || !preview_path(&path) {
            return Ok(false);
        }
        log.previews.push(id);
        let intent = Intent::browser(id, log, workspace_revision, path, ctx.now_ms());
        ctx.put_document(COMMAND, &intent)?;
        return Ok(true);
    }
    let Some(mut intent) =
        current.filter(|i| i.attempt == id && i.result.is_none() && i.deadline > ctx.now_ms())
    else {
        return Ok(false);
    };
    let Some(preview) = intent.preview.as_mut() else {
        return Ok(false);
    };
    if let PreviewAction::Click { step, x, y } = action {
        if !(1..=12).contains(&step) || x >= 768 || y >= 480 || preview.alive_until <= ctx.now_ms()
        {
            return Ok(false);
        }
        if step == preview.step {
            return Ok(preview.point == Some((x, y)));
        }
        if step != preview.step + 1 || preview.jpeg.is_none() {
            return Ok(false);
        }
        preview.step = step;
        preview.point = Some((x, y));
        preview.delivered = false;
        preview.jpeg = None;
        ctx.put_document(COMMAND, &intent)?;
    } else {
        command::stop_preview(ctx)?;
    }
    Ok(true)
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentPreviewFrame"))]
pub(crate) struct PreviewFrame {
    step: u8,
    expires_ms: i64,
    jpeg: Option<String>,
}

pub(crate) struct ReadPreview;

impl Read for ReadPreview {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
    type Input = (Key, IdentityKey, u32, Uuid, Option<u8>);
    type Output = Option<PreviewFrame>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (key, actor, epoch, id, after): Self::Input,
    ) -> Result<Self::Output> {
        let log = Journal::load(ctx, key, &actor, epoch)?;
        let Some(intent) = ctx.document::<Intent>(COMMAND)?.filter(|i| {
            i.attempt == id
                && i.deadline > ctx.now_ms()
                && i.result.is_none()
                && i.decision + 1 == log.revision()
        }) else {
            return Ok(None);
        };
        let Some(browser) = intent.preview else {
            return Ok(None);
        };
        if browser.alive_until != 0 && browser.alive_until <= ctx.now_ms() {
            return Ok(None);
        }
        Ok(Some(PreviewFrame {
            step: browser.step,
            expires_ms: intent.deadline,
            jpeg: browser.jpeg.filter(|_| after != Some(browser.step)),
        }))
    }
}
