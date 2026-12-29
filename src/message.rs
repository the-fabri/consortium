//! The host assigns one UUID to a message, including membership events.
//! A SQLite row number is only meaningful inside the database that owns it.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::{Uuid, Variant, Version};

const EXPECTED: &str = "expected a UUIDv4 message ID; run inbox or history to find the current UUID (numeric IDs are no longer supported)";

pub fn parse(s: &str) -> Result<Uuid, &'static str> {
    Uuid::parse_str(s)
        .ok()
        .filter(|id| {
            s.len() == 36
                && id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
        })
        .ok_or(EXPECTED)
}

pub fn id(value: &Value) -> Result<Uuid> {
    parse(value.as_str().context(EXPECTED)?).map_err(anyhow::Error::msg)
}

pub fn optional(value: &Value) -> Result<Option<Uuid>> {
    if value.is_null() {
        Ok(None)
    } else {
        id(value).map(Some)
    }
}

// Keep inbox rows and wake-ups identical even for short messages. Only a
// detail or history response has a DM body. Event bodies are metadata.
pub const PREVIEW_CHARS: usize = 120;

pub fn preview(item: &mut Value) {
    if item["kind"] != "dm" {
        return;
    }
    if let Some(fields) = item.as_object_mut()
        && let Some(Value::String(body)) = fields.remove("body")
    {
        let cut = body.char_indices().nth(PREVIEW_CHARS);
        let text = match cut {
            Some((end, _)) => body[..end].to_owned(),
            None => body,
        };
        fields.insert("preview".into(), text.into());
        fields.insert("truncated".into(), cut.is_some().into());
    }
}

// Even 32 full-size bodies escaped as six-byte JSON sequences fit within
// the link's 16 MiB response budget, including names and metadata.
pub const PAGE_SIZE: u16 = 32;

#[derive(Clone, Copy, Default, clap::Args)]
pub struct Page {
    /// Request a page with 1 to 32 messages
    #[arg(long,value_parser=clap::value_parser!(u16).range(1..=i64::from(PAGE_SIZE)))]
    pub limit: Option<u16>,
    /// Start after this message in the same inbox or history
    #[arg(long,value_parser=parse,value_name="UUID")]
    pub after: Option<Uuid>,
    /// Keep the last message of an earlier page's snapshot
    #[arg(long,value_parser=parse,value_name="UUID")]
    pub through: Option<Uuid>,
    /// Show the most recent page in chronological order
    #[arg(long, conflicts_with = "after")]
    pub latest: bool,
}

impl Page {
    // Queries fetch one extra item, in reverse order only for a latest page.
    pub fn finish(self, mut items: Vec<Value>, through: Option<String>) -> Value {
        let limit = usize::from(self.limit.unwrap_or(PAGE_SIZE));
        let more = items.len() > limit;
        items.truncate(limit);
        if self.latest {
            items.reverse();
        }
        let next = items
            .last()
            .filter(|_| more && !self.latest)
            .map(|m| &m["id"]);
        json!({"items":items,"next":next,"through":through})
    }

    pub fn requested(self) -> bool {
        self.limit.is_some() || self.after.is_some() || self.through.is_some() || self.latest
    }

    pub fn parse(args: &Value) -> Result<Self> {
        let limit = if args["limit"].is_null() {
            None
        } else {
            Some(
                args["limit"]
                    .as_u64()
                    .filter(|n| (1..=u64::from(PAGE_SIZE)).contains(n))
                    .context("expected limit from 1 to 32")? as u16,
            )
        };
        let latest = if args["latest"].is_null() {
            false
        } else {
            args["latest"].as_bool().context("expected latest flag")?
        };
        let after = optional(&args["after"])?;
        ensure!(!latest || after.is_none(), "latest conflicts with after");
        Ok(Self {
            limit,
            latest,
            after,
            through: optional(&args["through"])?,
        })
    }
}
