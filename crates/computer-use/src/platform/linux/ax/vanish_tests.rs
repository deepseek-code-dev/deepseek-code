//! A program destroys controls while its tree is read.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use zbus::object_server::ObjectServer;

const APP: &str = ":1.7";

fn path(name: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("/a/{name}")).unwrap()
}

struct Control {
    name: &'static str,
    children: Vec<&'static str>,
    /// Destroy this control when asked for its role, once.
    destroys: Option<(&'static str, Arc<AtomicBool>)>,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Control {
    #[zbus(property)]
    fn name(&self) -> String {
        self.name.into()
    }

    async fn get_role_name(&self, #[zbus(object_server)] server: &ObjectServer) -> String {
        if let Some((victim, done)) = &self.destroys {
            if !done.swap(true, Ordering::SeqCst) {
                let _ = server.remove::<Control, _>(path(victim)).await;
                let _ = server.remove::<Press, _>(path(victim)).await;
            }
        }
        "label".into()
    }

    fn get_state(&self) -> Vec<u32> {
        vec![0, 0]
    }

    fn get_children(&self) -> Vec<Object> {
        let object = |name: &&str| match *name {
            "null" => (APP.to_string(), OwnedObjectPath::try_from(NULL_PATH).unwrap()),
            name => (APP.to_string(), path(name)),
        };
        self.children.iter().map(object).collect()
    }

    fn get_interfaces(&self) -> Vec<String> {
        vec![ACTION.into()]
    }
}

/// Each control has one action with a name of its own.
struct Press(&'static str);

#[zbus::interface(name = "org.a11y.atspi.Action")]
impl Press {
    #[zbus(property, name = "NActions")]
    fn count(&self) -> i32 {
        1
    }

    fn get_name(&self, _index: i32) -> String {
        format!("press {}", self.0)
    }
}

/// root > (first, doomed, last); reading `first` destroys `victim`.
async fn program(victim: &'static str) -> (Connection, Registry) {
    let (ours, theirs) = tokio::net::UnixStream::pair().unwrap();
    let guid = zbus::Guid::generate();
    let done = Arc::new(AtomicBool::new(false));
    let mut server = zbus::connection::Builder::unix_stream(theirs)
        .server(guid)
        .unwrap()
        .p2p();
    for (name, children) in [
        ("root", vec!["null", "first", "doomed", "null", "last"]),
        ("first", vec![]),
        ("doomed", vec![]),
        ("last", vec![]),
    ] {
        let destroys = (name == "first").then(|| (victim, done.clone()));
        let control = Control {
            name,
            children,
            destroys,
        };
        server = server.serve_at(path(name), control).unwrap();
        server = server.serve_at(path(name), Press(name)).unwrap();
    }
    let client = zbus::connection::Builder::unix_stream(ours).p2p();
    let (server, conn) = tokio::try_join!(server.build(), client.build()).unwrap();
    let bus = Registry {
        conn,
        apps: Vec::new(),
        source: "test",
    };
    (server, bus)
}

#[tokio::test]
async fn a_vanished_control_is_left_out_and_the_others_keep_their_actions() {
    for structured in [false, true] {
        let (_server, bus) = program("doomed").await;
        let mut details = Vec::new();
        let tree = walk_from(
            &bus,
            Rect::default(),
            (APP.into(), path("root")),
            50,
            5,
            true,
            structured.then_some(&mut details),
        )
        .await
        .unwrap();
        assert!(tree.changed && !tree.truncated);
        let seen: Vec<_> = tree
            .nodes
            .iter()
            .map(|n| (n.index, n.name.as_str(), n.actions.join(",")))
            .collect();
        assert_eq!(
            seen,
            [
                (0, "root", "press root".to_string()),
                (1, "first", "press first".to_string()),
                (2, "last", "press last".to_string()),
            ]
        );
        // Null references are neither controls nor a sign of an unread part.
        let undescribed: Vec<_> = details.iter().map(|info| info.undescribed).collect();
        assert_eq!(undescribed, if structured { vec![2, 0, 0] } else { vec![] });
    }
}

#[tokio::test]
async fn a_vanished_window_is_stale() {
    let (server, bus) = program("doomed").await;
    let root = (APP.to_string(), path("root"));
    let _ = server
        .object_server()
        .remove::<Control, _>(path("root"))
        .await;
    let _ = server
        .object_server()
        .remove::<Press, _>(path("root"))
        .await;
    let result = walk_from(&bus, Rect::default(), root, 50, 5, false, None).await;
    assert!(matches!(result, Err(CuaError::StaleElement(_))));
}
