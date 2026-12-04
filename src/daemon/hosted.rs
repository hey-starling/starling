//! One private Unix listener hosts many logical Reason nodes in the same process.

use super::*;
use std::path::{Path, PathBuf};

struct Host {
    root: PathBuf,
    nodes: Mutex<HashMap<String, Arc<Node>>>,
    changes: tokio::sync::Mutex<()>,
}

struct Node {
    state: paths::State,
    current: Mutex<Arc<Daemon>>,
    restart: Arc<Notify>,
    rebuilding: tokio::sync::Mutex<()>,
    manager: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Node {
    fn load(state: &paths::State, restart: Arc<Notify>) -> Result<Arc<Daemon>> {
        let mut cfg = Config::load_at(&state.config())?;
        let expected = cfg.person.clone().ok_or_else(|| anyhow!("this hosted node has no owner"))?;
        if !cfg.headless {
            bail!("this state is not a headless logical node");
        }
        // Old hosted nodes must stop advertising repository settings when they reopen.
        let mut changed = false;
        for project in &mut cfg.projects {
            changed |= project.repository.take().is_some();
        }
        if changed {
            cfg.save_at(&state.config())?;
        }
        let key = load_key_at(&state.home)?;
        let mut d = Daemon::with_at(cfg, Store::open(&state.db(), state.inbox())?, key, state.clone())?;
        if d.person != expected {
            bail!("this node's team belongs to another owner");
        }
        if d.team_state().is_none() {
            d.machine = "grok-cloud".into();
        }
        d.hosted_restart = Some(restart);
        *d.reader.lock().unwrap() = Store::reader(&state.db(), state.inbox())?;
        let d = Arc::new(d);
        d.restore_sessions();
        d.deliver_restored();
        let unplaced = {
            let g = d.lock_inner();
            g.store.unplaced(g.team.as_ref().map(|t| t.id.as_str()))?
        };
        tokio::spawn(d.clone().resume_routing(unplaced));
        tokio::spawn(d.clone().config_loop());
        Ok(d)
    }

    fn open(state: paths::State) -> Result<Arc<Self>> {
        let restart = Arc::new(Notify::new());
        let current = Self::load(&state, restart.clone())?;
        let node = Arc::new(Self {
            state,
            current: Mutex::new(current),
            restart: restart.clone(),
            rebuilding: Default::default(),
            manager: Default::default(),
        });
        let weak = Arc::downgrade(&node);
        let manager = tokio::spawn(async move {
            loop {
                let Some(node) = weak.upgrade() else { return };
                match node.get().await {
                    Ok(d) => {
                        #[cfg(not(test))]
                        if d.team_state().is_some()
                            && d.net().is_none()
                            && let Err(e) = d.start_net().await
                        {
                            log(&format!("hosted logical node network unavailable: {e:#}"));
                        }
                        #[cfg(test)]
                        let _ = d;
                    }
                    Err(_) => log("hosted logical node unavailable; retrying independently"),
                }
                drop(node);
                tokio::select! {
                    _ = restart.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {},
                }
            }
        });
        *node.manager.lock().unwrap() = Some(manager);
        Ok(node)
    }

    async fn get(&self) -> Result<Arc<Daemon>> {
        let _one = self.rebuilding.lock().await;
        let old = self.current.lock().unwrap().clone();
        if !old.retired.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(old);
        }
        // Admitted requests may themselves need net_lock. Drain them before taking that lock.
        while old.under_way.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _network = old.net_lock.lock().await;
        if let Some(net) = old.net() {
            net.shutdown().await;
        }
        // A bad file leaves only this context unavailable. The next call or manager tick tries again.
        let d = Self::load(&self.state, self.restart.clone())?;
        *self.current.lock().unwrap() = d.clone();
        Ok(d)
    }

    async fn shutdown(&self) {
        if let Some(manager) = self.manager.lock().unwrap().take() {
            manager.abort();
        }
        let d = self.current.lock().unwrap().clone();
        d.retire();
        while d.under_way.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _network = d.net_lock.lock().await;
        if let Some(net) = d.net() {
            net.shutdown().await;
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.get_mut().unwrap().take() {
            manager.abort();
        }
        self.current.get_mut().unwrap().retire();
    }
}

impl Host {
    fn open(root: &Path) -> Result<Arc<Self>> {
        paths::ensure_private_dir(root)?;
        let root = root.canonicalize()?;
        paths::ensure_private_dir(&root.join("nodes"))?;
        let host = Arc::new(Self { root, nodes: Default::default(), changes: Default::default() });
        for entry in std::fs::read_dir(host.root.join("nodes"))? {
            let entry = entry?;
            let id = entry.file_name().to_string_lossy().into_owned();
            if valid_id(&id) && entry.file_type()?.is_dir() {
                match Node::open(paths::State::new(entry.path())) {
                    Ok(node) => {
                        host.nodes.lock().unwrap().insert(id, node);
                    }
                    Err(_) => log("one persisted hosted node is unavailable; other nodes remain ready"),
                }
            }
        }
        Ok(host)
    }

    async fn node(&self, id: &str) -> Result<Arc<Daemon>> {
        if !valid_id(id) {
            bail!("node_id must be 32 lowercase hexadecimal characters");
        }
        let found = self.nodes.lock().unwrap().get(id).cloned();
        let node = match found {
            Some(node) => node,
            None => {
                let _one = self.changes.lock().await;
                let found = self.nodes.lock().unwrap().get(id).cloned();
                match found {
                    Some(node) => node,
                    None => {
                        let state = paths::State::new(self.root.join("nodes").join(id));
                        if !state.config().is_file() {
                            bail!("this hosted node has not been registered");
                        }
                        let node = Node::open(state)?;
                        self.nodes.lock().unwrap().insert(id.into(), node.clone());
                        node
                    }
                }
            }
        };
        node.get().await
    }

    async fn create(self: &Arc<Self>, id: &str, person: &str, project: &str) -> Result<Value> {
        if !valid_id(id) {
            bail!("node_id must be 32 lowercase hexadecimal characters");
        }
        if !slug(person, 40) || !slug(project, 60) {
            bail!("person and project must be nonempty lowercase slugs");
        }
        let _one = self.changes.lock().await;
        let state = paths::State::new(self.root.join("nodes").join(id));
        paths::ensure_private_dir(&state.home)?;
        let folder = state.home.join("project");
        if state.config().exists() {
            let cfg = Config::load_at(&state.config())?;
            if !cfg.headless || cfg.person.as_deref() != Some(person) {
                bail!("this node is already bound to another owner");
            }
        } else {
            paths::ensure_private_dir(&folder)?;
            load_key_at(&state.home)?;
            let cfg = Config {
                person: Some(person.into()),
                headless: true,
                lan: false,
                projects: vec![config::Project {
                    name: Some(project.into()),
                    path: folder.to_str().ok_or_else(|| anyhow!("node directory must be UTF-8"))?.into(),
                    folders: Vec::new(),
                    description: None,
                    repository: None,
                    senders: None,
                    wake: true,
                    pick: false,
                    execution_mode: None,
                    workflows: Vec::new(),
                }],
                ..Default::default()
            };
            cfg.save_at(&state.config())?;
        }
        let found = self.nodes.lock().unwrap().get(id).cloned();
        let node = match found {
            Some(node) => node,
            None => {
                let node = Node::open(state)?;
                self.nodes.lock().unwrap().insert(id.into(), node.clone());
                node
            }
        };
        let d = node.get().await?;
        Ok(
            json!({"node_id":id,"person":d.person,"project":project,"machine":d.machine,"key":d.key.public().to_string()}),
        )
    }

    async fn project(&self, node_id: &str, request: &Value) -> Result<Value> {
        let d = self.node(node_id).await?;
        let _under_way = UnderWay::new(&d.under_way);
        d.ensure_active()?;
        let _editing = d.project_actions.lock().await;
        let receiver = request["receiver_id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or_else(|| anyhow!("receiver_id must be 32 lowercase hexadecimal characters"))?;
        let folder = if receiver == node_id {
            d.state.home.join("project")
        } else {
            d.state.home.join("projects").join(receiver)
        };
        // The host generates a stable mailbox folder; it does not configure Grok's workspace.
        paths::ensure_private_dir(&folder)?;
        let folder = std::fs::canonicalize(folder)?;
        if !folder.starts_with(std::fs::canonicalize(&d.state.home)?) {
            bail!("the receiver folder is outside its hosted node");
        }
        let path = folder.to_str().ok_or_else(|| anyhow!("the project folder must be UTF-8"))?;
        let cfg = Config::load_at(&d.state.config())?;
        let bot = request["bot"].as_str().unwrap_or("grok-bot");
        if !slug(bot, 60) {
            bail!("the mailbox name must be a lowercase slug");
        }
        match request["action"].as_str() {
            Some("save") => {
                let name = request["project"]
                    .as_str()
                    .filter(|name| slug(name, 40))
                    .ok_or_else(|| anyhow!("the project name must be a lowercase slug"))?;
                let description = request.get("description").and_then(Value::as_str);
                let (mut project, new) = cfg.plan_project(path, Some(name), description, false)?;
                project.repository = None;
                project.pick = false;
                d.register_project(&cfg, path, project, new, false, None, None, None, None, false).await?;
                Ok(json!({"project":name,"path":path,"bot":bot}))
            }
            Some("remove") => {
                let name = config::project_name_at(&cfg, path);
                if name.is_some() {
                    d.remove_project(path)?;
                }
                // Keep the private folder, key and history. Re-association can restore its mailbox.
                Ok(json!({"project":name,"path":path,"bot":bot}))
            }
            _ => bail!("unknown hosted project operation"),
        }
    }

    async fn serve(self: Arc<Self>, stream: ipc::Accepted) {
        let (rd, mut wr) = tokio::io::split(stream);
        let mut rd = BufReader::new(rd);
        let line = match ipc::read_line(&mut rd).await {
            Ok(Some(line)) => line,
            _ => return,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(e) => {
                let _ = reply(&mut wr, bad_request(&line, e)).await;
                return;
            }
        };
        let id = value["id"].as_u64().unwrap_or(0);
        let node_id = value["node_id"].as_str().unwrap_or("");
        let result = match value["op"].as_str() {
            Some("hosted_status") => Ok(json!({"ready":true})),
            Some("hosted_verify_management") => {
                let request = value.get("request").cloned().unwrap_or(Value::Null);
                let membership_only = match value.get("membership_only") {
                    None => false,
                    Some(Value::Bool(only)) => *only,
                    _ => {
                        let _ = reply(&mut wr, Reply::err(id, anyhow!("membership_only must be a boolean"))).await;
                        return;
                    }
                };
                if node_id.is_empty() {
                    grok::verify_management(request, None, membership_only)
                } else {
                    match self.node(node_id).await {
                        Ok(node) => grok::verify_management(request, Some(&node), membership_only),
                        Err(error) => Err(error),
                    }
                }
            }
            Some("hosted_project") => self.project(node_id, &value).await,
            Some("hosted_create_node") => {
                self.create(
                    node_id,
                    value["person"].as_str().unwrap_or(""),
                    value["project"].as_str().unwrap_or("grok"),
                )
                .await
            }
            _ => match self.node(node_id).await {
                Ok(d) => {
                    d.serve_parts(rd, wr, Some(line), Some(node_id.into())).await;
                    return;
                }
                Err(e) => Err(e),
            },
        };
        let result = match result {
            Ok(value) => Reply::ok(id, value),
            Err(e) => Reply::err(id, e),
        };
        let _ = reply(&mut wr, result).await;
    }

    async fn shutdown(&self) {
        let nodes: Vec<_> = self.nodes.lock().unwrap().values().cloned().collect();
        for node in nodes {
            node.shutdown().await;
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn slug(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(super) fn allows(d: &Daemon, request: &Request) -> bool {
    match request {
        Request::Join { person, proof, .. } | Request::CreateTeam { person, proof, .. } => {
            person == &d.person
                && proof.as_deref().is_none_or(|jws| {
                    crate::network::proof::verify(jws, &d.key.public()).is_ok_and(|p| p.name == d.person)
                })
        }
        Request::Register { .. }
        | Request::SetStatus { .. }
        | Request::Who { .. }
        | Request::Send { .. }
        | Request::Inbox { .. }
        | Request::Unread { .. }
        | Request::Messages { .. }
        | Request::MessageThread { .. }
        | Request::StopWaiting { .. }
        | Request::Delivered { .. }
        | Request::Hook(_)
        | Request::Attach { .. }
        | Request::Proof { .. }
        | Request::Invite { .. }
        | Request::Team
        | Request::Link { .. }
        | Request::Remove { .. }
        | Request::Leave { .. }
        | Request::SetRelay { .. }
        | Request::Sent { .. }
        | Request::Version
        | Request::HistoryScope { .. } => true,
        Request::Projects { refresh_candidates } => !refresh_candidates,
        _ => false,
    }
}

async fn reply<W: tokio::io::AsyncWrite + Unpin>(wr: &mut W, value: Reply) -> Result<()> {
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    wr.write_all(&line).await?;
    Ok(())
}

pub(crate) async fn run(root: &Path, socket: &Path) -> Result<()> {
    paths::ensure_private_dir(root)?;
    let _lock = util::lock(&root.join("hosted.lock"), false)?
        .ok_or_else(|| anyhow!("another shared host owns this data directory"))?;
    let host = Host::open(root)?;
    let parent = socket.parent().ok_or_else(|| anyhow!("the hosted socket needs a parent directory"))?;
    paths::ensure_private_dir(parent)?;
    let listener = ipc::bind_socket(socket)?;
    if let Some((from, to)) = util::raise_open_files(OPEN_FILES) {
        log(&format!("hosted open files: raised the limit from {from} to {to}"));
    }
    let accepting = async {
        let mut accepting = Accepting::new("the hosted socket");
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    accepting.accepted();
                    tokio::spawn(host.clone().serve(stream));
                }
                Err(e) => accepting.failed(&e).await,
            }
        }
    };
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! { _ = accepting => {}, _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
    host.shutdown().await;
    let _ = std::fs::remove_file(socket);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        std::env::temp_dir().join(format!("reason-hosted-{}", ulid::Ulid::generate()))
    }

    async fn call(host: &Arc<Host>, request: Value) -> Result<Value> {
        let (server, client) = tokio::net::UnixStream::pair()?;
        tokio::spawn(host.clone().serve(server));
        let (rd, mut wr) = tokio::io::split(client);
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        wr.write_all(&bytes).await?;
        let line =
            ipc::read_line(&mut BufReader::new(rd)).await?.ok_or_else(|| anyhow!("host closed without replying"))?;
        let reply: Reply = serde_json::from_str(&line)?;
        if !reply.ok {
            bail!("{}", reply.error.unwrap_or_default());
        }
        Ok(reply.result.unwrap())
    }

    #[tokio::test]
    async fn hosted_project_changes_are_isolated_and_survive_restart() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let (a, b) = ("a".repeat(32), "b".repeat(32));
        host.create(&a, "alice", "grok").await.unwrap();
        host.create(&b, "bob", "grok").await.unwrap();
        let first = call(
            &host,
            json!({"id":1,"op":"hosted_project","node_id":a,"action":"save",
            "receiver_id":"1".repeat(32),"project":"reason","bot":"reason-grok",
            "description":"Reason development","repository":"maxgent-ai/reason","workdir":"/not/a/server/folder"}),
        )
        .await;
        assert!(first.is_ok(), "an owner node must register a second communication project: {first:?}");
        let first = first.unwrap();
        assert_ne!(first["path"], "/not/a/server/folder", "a cloud workdir must never become a server path");
        let d = host.node(&a).await.unwrap();
        assert_eq!(d.cfg().projects.len(), 2);
        let directory = d.who(None, None, false).await.unwrap();
        assert_eq!(directory.sessions.iter().find(|row| row.name == "reason").unwrap().repo, None);
        // Editing an existing association must also discard repository metadata from older releases.
        let mut cfg = Config::load_at(&d.state.config()).unwrap();
        cfg.projects.iter_mut().find(|p| p.name() == "reason").unwrap().repository = Some("old/project".into());
        cfg.save_at(&d.state.config()).unwrap();
        call(
            &host,
            json!({"id":2,"op":"hosted_project","node_id":a,"action":"save",
            "receiver_id":"1".repeat(32),"project":"reason","bot":"reason-grok"}),
        )
        .await
        .unwrap();
        assert_eq!(d.cfg().projects.iter().find(|p| p.name() == "reason").unwrap().repository, None);
        assert_eq!(host.node(&b).await.unwrap().cfg().projects.len(), 1, "another owner's projects are untouched");
        let key = d.key.public();
        let mut cfg = Config::load_at(&d.state.config()).unwrap();
        cfg.projects.iter_mut().find(|p| p.name() == "reason").unwrap().repository = Some("legacy/project".into());
        cfg.save_at(&d.state.config()).unwrap();
        host.shutdown().await;
        drop(host);
        let host = Host::open(&root).unwrap();
        assert!(host.create(&a, "alice", "grok").await.is_ok(), "reopening must allow a node with multiple projects");
        let back = host.node(&a).await.unwrap();
        assert_eq!(back.key.public(), key);
        assert_eq!(back.cfg().projects.len(), 2);
        let mut cfg = Config::load_at(&back.state.config()).unwrap();
        assert!(cfg.projects.iter().all(|project| project.repository.is_none()));
        assert!(back.who(None, None, false).await.unwrap().sessions.iter().all(|session| session.repo.is_none()));
        let folder = std::path::Path::new(first["path"].as_str().unwrap());
        cfg.projects.iter_mut().find(|p| p.path == folder.to_str().unwrap()).unwrap().path =
            folder.parent().unwrap().join(".").join(folder.file_name().unwrap()).display().to_string();
        cfg.save_at(&back.state.config()).unwrap();
        call(&host, json!({"id":2,"op":"hosted_project","node_id":a,"action":"remove","receiver_id":"1".repeat(32)}))
            .await
            .unwrap();
        assert_eq!(back.cfg().projects.len(), 1);
        assert!(
            std::path::Path::new(first["path"].as_str().unwrap()).exists(),
            "removing the association keeps its data"
        );
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn hosted_team_anchor_admits_other_owners_but_not_nonmembers() {
        use crate::network::team::Signed;
        let root = root();
        let host = Host::open(&root).unwrap();
        let a = "a".repeat(32);
        host.create(&a, "alice", "grok").await.unwrap();
        let d = host.node(&a).await.unwrap();
        let owner = SecretKey::generate();
        let bob = SecretKey::generate();
        let outsider = SecretKey::generate();
        let mut team = TeamState::found("management-test", "alice", "owners-mac", &owner);
        team.put_member(&owner, bob.public(), "bob", "bobs-mac", true);
        d.lock_inner().team = Some(team.clone());
        let mut body = json!({"account_id":format!("bob_{}", team.id),"person":"bob","team_id":team.id,
            "at":util::now_ms(),"action":"enroll","data":{}});
        let request = Signed::new(body.clone(), &bob, &team.id, "grok-manage-v1");
        assert!(
            call(&host, json!({"id":1,"op":"hosted_verify_management","node_id":a,"request":request})).await.is_err(),
            "a different owner cannot manage the anchor's account"
        );
        for action in ["list", "enroll"] {
            body["action"] = json!(action);
            let request = Signed::new(body.clone(), &bob, &team.id, "grok-manage-v1");
            let verified = call(
                &host,
                json!({"id":2,"op":"hosted_verify_management","node_id":a,
                "membership_only":true,"request":request}),
            )
            .await;
            assert!(verified.is_ok(), "an admitted teammate may use the team anchor for {action}: {verified:?}");
            let outsider = Signed::new(body.clone(), &outsider, &team.id, "grok-manage-v1");
            assert!(
                call(
                    &host,
                    json!({"id":3,"op":"hosted_verify_management","node_id":a,
                    "membership_only":true,"request":outsider})
                )
                .await
                .is_err(),
                "a valid signature from a nonmember cannot authorize public enrollment"
            );
        }
        for action in ["save", "remove", "rotate", "test"] {
            body["action"] = json!(action);
            let request = Signed::new(body.clone(), &bob, &team.id, "grok-manage-v1");
            assert!(
                call(
                    &host,
                    json!({"id":4,"op":"hosted_verify_management","node_id":a,
                    "membership_only":true,"request":request})
                )
                .await
                .is_err(),
                "team membership cannot authorize another owner's {action}"
            );
        }
        body["action"] = json!("enroll");
        let request = Signed::new(body.clone(), &bob, &team.id, "grok-manage-v1");
        assert!(
            call(&host, json!({"id":5,"op":"hosted_verify_management","membership_only":true,"request":request}))
                .await
                .is_err(),
            "membership verification always requires a registered team anchor"
        );
        team.admissions.remove(&bob.public().to_string());
        d.lock_inner().team = Some(team.clone());
        assert!(
            call(
                &host,
                json!({"id":6,"op":"hosted_verify_management","node_id":a,
                "membership_only":true,"request":request})
            )
            .await
            .is_err(),
            "a member record without admission cannot use the team anchor"
        );
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn hosted_management_requires_the_owners_fresh_signed_request() {
        use crate::network::team::Signed;
        let root = root();
        let host = Host::open(&root).unwrap();
        let a = "a".repeat(32);
        host.create(&a, "alice", "grok").await.unwrap();
        let d = host.node(&a).await.unwrap();
        let owner = SecretKey::generate();
        let team = TeamState::found("management-test", "alice", "owners-mac", &owner);
        {
            let mut inner = d.lock_inner();
            inner.store.set("team", &serde_json::to_string(&team).unwrap()).unwrap();
            inner.team = Some(team.clone());
        }
        let body = json!({"account_id":"alice","person":"alice","team_id":team.id,
            "at":util::now_ms(),"action":"list","data":{}});
        let request = Signed::new(body.clone(), &owner, &team.id, "grok-manage-v1");
        let verified = call(&host, json!({"id":1,"op":"hosted_verify_management","request":request})).await;
        assert!(
            verified.is_ok(),
            "a fresh cryptographically valid management request must pass precheck: {verified:?}"
        );
        let result =
            call(&host, json!({"id":2,"op":"hosted_verify_management","node_id":a,"request":request})).await.unwrap();
        assert_eq!(result["person"], "alice");
        assert_eq!(result["valid"], true);
        let mut changed = serde_json::to_value(&request).unwrap();
        changed["body"]["data"] = json!({"project":"forged"});
        assert!(
            call(&host, json!({"id":3,"op":"hosted_verify_management","node_id":a,"request":changed})).await.is_err()
        );
        let outsider = SecretKey::generate();
        let outsider = Signed::new(body.clone(), &outsider, &team.id, "grok-manage-v1");
        assert!(
            call(&host, json!({"id":4,"op":"hosted_verify_management","node_id":a,"request":outsider})).await.is_err(),
            "a valid signature from another key is not owner authorization"
        );
        let unadmitted = SecretKey::generate();
        let mut incomplete = team.clone();
        incomplete.put_member(&owner, unadmitted.public(), "alice", "not-admitted", true);
        incomplete.admissions.remove(&unadmitted.public().to_string());
        assert!(incomplete.member(&unadmitted.public()).unwrap().active);
        assert!(!incomplete.is_active(&unadmitted.public()));
        d.lock_inner().team = Some(incomplete);
        let unadmitted = Signed::new(body.clone(), &unadmitted, &team.id, "grok-manage-v1");
        assert!(
            call(&host, json!({"id":6,"op":"hosted_verify_management","node_id":a,"request":unadmitted}))
                .await
                .is_err(),
            "an active member record without an admission chain cannot authorize cloud management"
        );
        let mut stale = body;
        stale["at"] = json!(util::now_ms() - 301_000);
        let stale = Signed::new(stale, &owner, &team.id, "grok-manage-v1");
        assert!(
            call(&host, json!({"id":5,"op":"hosted_verify_management","node_id":a,"request":stale})).await.is_err()
        );
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_registers_two_isolated_logical_nodes_without_child_processes() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let a = call(&host, json!({"id":1,"op":"hosted_create_node","node_id":"a".repeat(32),"person":"alice"})).await;
        assert!(a.is_ok(), "one shared host must register an independent Alice node: {a:?}");
        let b = call(&host, json!({"id":2,"op":"hosted_create_node","node_id":"b".repeat(32),"person":"bob"})).await;
        assert!(b.is_ok(), "one shared host must also register an independent Bob node: {b:?}");
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a["person"], "alice");
        assert_eq!(b["person"], "bob");
        assert_ne!(a["key"], b["key"]);
        assert!(a.get("path").is_none() && b.get("path").is_none());
        assert!(host.create(&"a".repeat(32), "bob", "grok").await.is_err(), "a node cannot be rebound");
        for (id, person) in [("a".repeat(32), "alice"), ("b".repeat(32), "bob")] {
            let d = host.node(&id).await.unwrap();
            let cwd = d.cfg().projects[0].path.clone();
            for session in ["bot", "writer"] {
                call(&host,json!({"id":3,"node_id":id,"op":"hook","agent":"grok","event":"stop","session_id":session,"cwd":cwd,"mail":false,"from_host":false})).await.unwrap();
            }
            let address = d.addr(&d.lock_inner().live["grok:bot"].name);
            call(&host,json!({"id":4,"node_id":id,"op":"send","from":"grok:writer","to":address,"body":person,"wake":false,"idempotency_key":"same-job"})).await.unwrap();
        }
        for (id, person) in [("a".repeat(32), "alice"), ("b".repeat(32), "bob")] {
            let inbox = call(&host, json!({"id":5,"node_id":id,"op":"inbox","key":"grok:bot","peek":true,"limit":21}))
                .await
                .unwrap();
            assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
            assert_eq!(inbox["messages"][0]["body"], person, "one node cannot receive another owner's mailbox");
        }
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_reopens_persisted_nodes_without_replacing_their_keys() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let first = host.create(&"a".repeat(32), "alice", "grok").await;
        assert!(first.is_ok(), "a shared node must be enrolled before its host can restart: {first:?}");
        drop(host);
        let host = Host::open(&root).unwrap();
        let again = host.create(&"a".repeat(32), "alice", "grok").await.unwrap();
        assert_eq!(again, first.unwrap(), "restarting the shared host keeps the same logical identity");
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_restarts_only_the_requested_node_and_preserves_unread_mail() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let (a, b) = ("a".repeat(32), "b".repeat(32));
        host.create(&a, "alice", "grok").await.unwrap();
        host.create(&b, "bob", "grok").await.unwrap();
        let alice = host.node(&a).await.unwrap();
        let bob = host.node(&b).await.unwrap();
        let cwd = alice.cfg().projects[0].path.clone();
        call(&host,json!({"id":1,"node_id":a,"op":"hook","agent":"grok","event":"stop","session_id":"bot","cwd":cwd,"mail":false,"from_host":false})).await.unwrap();
        let address = alice.addr(&alice.lock_inner().live["grok:bot"].name);
        let mut message = Message::plain("peer/agent", &address, "survives Alice's restart");
        alice.lock_inner().store.insert(&mut message, false).unwrap();
        let key = alice.key.public();
        alice.restart_soon();
        let back = host.node(&a).await.unwrap();
        assert!(!Arc::ptr_eq(&alice, &back));
        assert_eq!(back.key.public(), key);
        assert!(Arc::ptr_eq(&bob, &host.node(&b).await.unwrap()), "Bob's running context is not restarted");
        // The gateway refreshes its stable mailbox hook when the transport reconnects.
        call(&host,json!({"id":2,"node_id":a,"op":"hook","agent":"grok","event":"stop","session_id":"bot","cwd":cwd,"mail":false,"from_host":false})).await.unwrap();
        let inbox = call(&host, json!({"id":2,"node_id":a,"op":"inbox","key":"grok:bot","peek":true,"limit":21}))
            .await
            .unwrap();
        assert_eq!(inbox["messages"][0]["id"], message.id);
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_waits_for_a_retired_nodes_pending_bind_before_reopening_it() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let (a, b) = ("a".repeat(32), "b".repeat(32));
        host.create(&a, "alice", "grok").await.unwrap();
        host.create(&b, "bob", "grok").await.unwrap();
        let old = host.node(&a).await.unwrap();
        let bob = host.node(&b).await.unwrap();
        let mut team = TeamState::found("isolated", &old.person, &old.machine, &old.key);
        team.set_relay(&old.key, Some("https://127.0.0.1:1".into()));
        {
            let mut g = old.lock_inner();
            g.store.set("team", &serde_json::to_string(&team).unwrap()).unwrap();
            g.team = Some(team);
        }
        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *old.net_bind_gate.lock().unwrap() = Some((entered.clone(), release.clone()));
        let binding = tokio::spawn({
            let old = old.clone();
            async move { old.start_net().await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("the isolated bind reaches publication");
        old.restart_soon();
        let reopening = tokio::spawn({
            let host = host.clone();
            let a = a.clone();
            async move { host.node(&a).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let reopened_during_bind = reopening.is_finished();
        release.notify_one();
        let bound = binding.await.unwrap();
        let current = reopening.await.unwrap().unwrap();
        let old_published = old.net().is_some();
        if let Some(net) = old.net() {
            net.shutdown().await;
        }
        assert!(!reopened_during_bind, "a new logical node must wait for the old node's pending bind");
        assert!(bound.is_err(), "a bind completed after retirement must be discarded");
        assert!(!old_published, "a retired instance must not publish a late network");
        assert_eq!(current.key.public(), old.key.public());
        assert!(Arc::ptr_eq(&bob, &host.node(&b).await.unwrap()));
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_drains_admitted_work_before_taking_the_network_lock() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let a = "a".repeat(32);
        host.create(&a, "alice", "grok").await.unwrap();
        let old = host.node(&a).await.unwrap();
        let admitted = UnderWay::new(&old.under_way);
        old.restart_soon();
        let reopening = tokio::spawn({
            let host = host.clone();
            async move { host.node(&a).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!reopening.is_finished(), "a replacement must wait for admitted mutations to finish");
        assert!(old.net_lock.try_lock().is_ok(), "an admitted operation may still need the network lock to finish");
        drop(admitted);
        assert!(!Arc::ptr_eq(&old, &reopening.await.unwrap().unwrap()));
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shared_host_retirement_keeps_a_teammates_message_in_the_senders_outbox() {
        let d = Arc::new(super::super::test_daemon(Config { headless: true, ..Default::default() }));
        let bob = super::super::test_team(&d);
        d.retire();
        let error = d
            .receive(bob.public(), Message::plain("bob/agent", d.addr("mailbox"), "retry this after the node restarts"))
            .unwrap_err();
        let (state, _) = crate::network::net::not_taken(&error);
        assert_eq!(state, "retry", "retirement is temporary; refusing would delete the sender's durable outbox entry");
    }

    #[tokio::test]
    async fn shared_host_rejects_switching_nodes_on_an_existing_connection() {
        let root = root();
        let host = Host::open(&root).unwrap();
        let (a, b) = ("a".repeat(32), "b".repeat(32));
        host.create(&a, "alice", "grok").await.unwrap();
        host.create(&b, "bob", "grok").await.unwrap();
        let (server, client) = tokio::net::UnixStream::pair().unwrap();
        tokio::spawn(host.clone().serve(server));
        let (rd, mut wr) = tokio::io::split(client);
        let mut rd = BufReader::new(rd);
        for (id, node, ok) in [(1, &a, true), (2, &b, false)] {
            let mut frame = serde_json::to_vec(&json!({"id":id,"node_id":node,"op":"projects"})).unwrap();
            frame.push(b'\n');
            wr.write_all(&frame).await.unwrap();
            let response: Reply = serde_json::from_str(&ipc::read_line(&mut rd).await.unwrap().unwrap()).unwrap();
            assert_eq!(response.ok, ok, "a connection cannot select another identity after it is bound");
        }
        host.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
