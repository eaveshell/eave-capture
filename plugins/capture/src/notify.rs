//! Notifications, sent like any app's: `Notify` on `org.freedesktop.Notifications`, on the
//! session bus (eave's D-52). Whoever owns that name shows them: eave's own engine
//! (eave-notifications) or mako, dunst, swaync. The actions picked on them come back as its
//! signals.

use std::collections::HashMap;
use std::path::Path;

use eave_dbus::zbus::zvariant::Value;
use eave_dbus::zbus::{self, MatchRule, MessageStream};
use futures_util::{Stream, StreamExt, stream};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What a notification is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Screenshot,
    #[expect(dead_code, reason = "recordings come with the recorder")]
    Recording,
}

impl Kind {
    fn app(self) -> &'static str {
        match self {
            Self::Screenshot => "Screenshot",
            Self::Recording => "Screen recording",
        }
    }

    fn saved(self) -> &'static str {
        match self {
            Self::Screenshot => "Screenshot saved",
            Self::Recording => "Recording saved",
        }
    }
}

/// The actions on a saved file's notification, key and label. `default` is a click on it.
pub fn actions(kind: Kind, editor: bool) -> Vec<(&'static str, &'static str)> {
    let mut actions = vec![("default", "Open")];
    if kind == Kind::Screenshot && editor {
        actions.push(("edit", "Edit"));
    }
    actions.extend([("folder", "Show in folder"), ("delete", "Delete")]);
    actions
}

/// Says `file` was saved, with it as the picture if it's a screenshot, and returns the
/// notification's id. `editor` offers Edit.
pub async fn send(kind: Kind, file: &Path, editor: bool) -> zbus::Result<u32> {
    let name = file
        .file_name()
        .map_or_else(|| file.to_string_lossy(), |name| name.to_string_lossy());
    let path = file.to_string_lossy();
    let mut hints = HashMap::new();
    if kind == Kind::Screenshot {
        hints.insert("image-path", Value::from(path.as_ref()));
    }
    let actions = actions(kind, editor)
        .into_iter()
        .flat_map(|(key, label)| [key, label])
        .collect();
    notify(kind, kind.saved(), &name, actions, hints).await
}

/// Says something went wrong: `summary`, and `body` for where and why.
pub async fn problem(kind: Kind, summary: &str, body: &str) -> zbus::Result<u32> {
    notify(kind, summary, body, Vec::new(), HashMap::new()).await
}

async fn notify(
    kind: Kind,
    summary: &str,
    body: &str,
    actions: Vec<&str>,
    hints: HashMap<&str, Value<'_>>,
) -> zbus::Result<u32> {
    let connection = eave_dbus::session().await?;
    let reply = connection
        .call_method(
            Some(NAME),
            PATH,
            Some(NAME),
            "Notify",
            &(kind.app(), 0u32, "", summary, body, actions, hints, -1i32),
        )
        .await?;
    reply.body().deserialize()
}

/// Takes the notification `id` away.
pub async fn close(id: u32) -> zbus::Result<()> {
    let connection = eave_dbus::session().await?;
    connection
        .call_method(Some(NAME), PATH, Some(NAME), "CloseNotification", &(id,))
        .await?;
    Ok(())
}

/// What the notification server said about one of the notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// An action was picked, by key.
    Action(u32, String),
    /// It closed.
    Closed(u32),
}

/// Every signal of the notification server, from now on. Not only about ours: the caller keeps
/// to the ids it was given.
pub fn signals() -> impl Stream<Item = Signal> {
    stream::once(async {
        let stream = async {
            let connection = eave_dbus::session().await?;
            let rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NAME)?
                .path(PATH)?
                .build();
            MessageStream::for_match_rule(rule, &connection, Some(64)).await
        };
        match stream.await {
            Ok(messages) => messages
                .filter_map(|message| async move { signal(&message.ok()?) })
                .boxed(),
            Err(error) => {
                eprintln!("eave-capture: not hearing back from notifications: {error}");
                stream::empty().boxed()
            }
        }
    })
    .flatten()
}

fn signal(message: &zbus::Message) -> Option<Signal> {
    let header = message.header();
    let body = message.body();
    match header.member()?.as_str() {
        "ActionInvoked" => {
            let (id, key): (u32, String) = body.deserialize().ok()?;
            Some(Signal::Action(id, key))
        }
        "NotificationClosed" => {
            let (id, _reason): (u32, u32) = body.deserialize().ok()?;
            Some(Signal::Closed(id))
        }
        _ => None,
    }
}
