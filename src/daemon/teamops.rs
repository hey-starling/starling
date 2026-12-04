//! Team membership and the network: create, join, invite, remove, leave; and what the network layer asks of us.

use super::{Daemon, Inner, log};
use crate::{
    CLI,
    config::Config,
    network::invite,
    network::join_link,
    network::net::{self, JoinRequest, Net, Remote, Wire},
    network::proof,
    network::team::{self, TeamState, Ticket},
    proto::*,
    util,
};
use anyhow::{Result, anyhow, bail};
use iroh::{EndpointAddr, EndpointId};
use std::{collections::HashMap, collections::HashSet, sync::Arc, time::Duration};

const SHORT_TEAM_LINK: &str = "team-short-link";

fn is_private(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

impl Daemon {
    pub fn team_state(&self) -> Option<TeamState> {
        self.lock_inner().team.clone()
    }

    pub fn team_id(&self) -> Option<String> {
        self.lock_inner().team.as_ref().map(|t| t.id.clone())
    }

    pub fn is_member(&self, id: &EndpointId) -> bool {
        let g = self.lock_inner();
        self.ensure_active().is_ok() && g.team.as_ref().is_some_and(|t| t.is_active(id))
    }

    /// Teammates' machines to stay connected to.
    pub fn peer_ids(&self) -> Vec<EndpointId> {
        let me = self.key.public();
        let g = self.lock_inner();
        g.team.as_ref().map(|t| t.active().map(|m| m.endpoint).filter(|e| *e != me).collect()).unwrap_or_default()
    }

    fn save_team(&self, g: &Inner) -> Result<()> {
        self.ensure_active()?;
        match &g.team {
            Some(t) => g.store.set("team", &serde_json::to_string(t)?),
            None => g.store.delete_prefix("team"),
        }
    }

    /// The network again, on the way to the relays that gets through now (see `net::route_loop`), if `net` is still
    /// the one running: not if it was replaced or stopped meanwhile (a join under way).
    pub(crate) async fn restart_net(self: &Arc<Self>, net: &Arc<Net>) {
        let _one = self.net_lock.lock().await;
        if self.ensure_active().is_err() {
            return;
        }
        if !self.net().is_some_and(|n| Arc::ptr_eq(&n, net)) {
            return;
        }
        if let Err(e) = self.start_net_now().await {
            log(&format!("network not started: {e:#}"));
        }
    }

    pub(super) async fn start_net(self: &Arc<Self>) -> Result<()> {
        let _one = self.net_lock.lock().await;
        self.start_net_now().await
    }

    /// Stops the network, if one runs (with `net_lock` held).
    async fn stop_net_now(&self) {
        let old = self.net.write().unwrap().take();
        if let Some(net) = old {
            net.shutdown().await;
        }
    }

    /// Starts the team's network in place of the one running, if any (with `net_lock` held). Invite codes made here
    /// that are still good are listened for on it.
    async fn start_net_now(self: &Arc<Self>) -> Result<()> {
        self.ensure_active()?;
        let team = self.team_state().ok_or_else(|| anyhow!("not in a team"))?;
        self.stop_net_now().await;
        let relay = team.meta.body.relay.as_deref();
        let endpoint =
            net::bind_for(self.key.clone(), relay, self.cfg().lan(), self.cfg().port(), &self.route_file()).await?;
        #[cfg(test)]
        let gate = self.net_bind_gate.lock().unwrap().clone();
        #[cfg(test)]
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        // Last known presence of each machine, so `who --all` shows offline teammates after a restart.
        let mut remote = HashMap::new();
        {
            let g = self.lock_inner();
            for m in team.active() {
                if let Some(rem) = g
                    .store
                    .get(&format!("presence:{}", m.endpoint))?
                    .and_then(|s| serde_json::from_str::<Remote>(&s).ok())
                {
                    remote.insert(m.endpoint, rem);
                }
            }
        }
        let unpublished = endpoint.endpoint.clone();
        let net = {
            let mut publishing = self.net.write().unwrap();
            if self.ensure_active().is_err() {
                None
            } else {
                let net = Net::start(self, endpoint, relay, remote);
                *publishing = Some(net.clone());
                Some(net)
            }
        };
        let Some(net) = net else {
            unpublished.close().await;
            bail!("this logical node retired while its network was binding");
        };
        log(&format!("team {} · machine {}", team.shown_name(), net.id().fmt_short()));
        // Invite codes made here that are still good: listen for them again.
        let codes: Vec<(String, i64)> = {
            let g = self.lock_inner();
            g.store
                .prefixed("code:")?
                .into_iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("code:")?.to_string(), v.parse().ok()?)))
                .collect()
        };
        for (code, expires) in codes {
            self.ensure_active()?;
            if team.invite_unused(&invite::secret(&code)) {
                net.listen_invite(invite::key(&code), expires, relay, self.cfg().lan()).await?;
            } else {
                let g = self.lock_inner();
                self.ensure_active()?;
                g.store.delete_prefix(&format!("code:{code}"))?;
            }
        }
        Ok(())
    }

    pub fn save_presence(&self, id: &EndpointId, rem: &Remote) {
        if let Ok(s) = serde_json::to_string(rem) {
            let g = self.inner_briefly();
            if self.ensure_active().is_err() {
                return;
            }
            let _ = g.store.set(&format!("presence:{id}"), &s);
        }
    }

    /// Takes what the machine `peer` told of how messages this one sent it get on (`progress`), into their records.
    pub fn take_progress(&self, peer: &EndpointId, progress: &[crate::progress::Progress]) {
        if progress.is_empty() {
            return;
        }
        let g = self.inner_briefly();
        if self.ensure_active().is_err() {
            return;
        }
        let (Some(team), Some(m)) = (g.team.as_ref(), g.team.as_ref().and_then(|t| t.member(peer))) else { return };
        let (team, person, machine) = (team.id.clone(), m.person.clone(), m.machine.clone());
        for p in progress {
            if let Err(e) = g.store.take_progress(&team, &person, &machine, p) {
                log(&format!("recording how {} got on at {machine}: {e:#}", p.id));
            }
        }
    }

    /// What the machine `peer` said to expect of the message `id` this one sent it, and whether the session there
    /// has no tool to answer with.
    pub fn take_expect(
        &self,
        peer: &EndpointId,
        id: &str,
        expect: Option<String>,
        no_reply: bool,
        delivered_session: Option<String>,
    ) -> Option<String> {
        let g = self.inner_briefly();
        self.ensure_active().ok()?;
        let m = g.team.as_ref().and_then(|t| t.member(peer))?;
        let team = g.team.as_ref()?.id.clone();
        let record = g.store.record_by_id(id).ok().flatten()?;
        if record.direction != crate::proto::Direction::Outgoing
            || record.sender.team.as_deref() != Some(&team)
            || record.recipient.person != m.person
            || record.recipient.machine.as_deref() != Some(&m.machine)
        {
            return None;
        }
        let p = crate::progress::Progress {
            id: id.into(),
            stage: String::new(),
            // Acknowledgements have no route timestamp: they fill a blank but never undo newer presence.
            at: 0,
            delivered_session,
            expect,
            no_reply,
            why: None,
            to: None,
        };
        let _ = g.store.take_progress(&team, &m.person, &m.machine, &p);
        g.store.delivered_session_of(id).ok().flatten()
    }

    /// How the messages the session `from` sent get on, the latest ten, or the one `id` of them (`Request::Sent`).
    pub fn sent_status(&self, from: &str, id: Option<&str>) -> Result<Vec<crate::proto::MessageRecord>> {
        let mut records = {
            let g = self.inner_briefly();
            let live =
                g.live.get(from).or_else(|| g.live.values().find(|l| self.addr(&l.name) == from || l.name == from));
            // Not running now (a terminal's, until it sends again after a restart): as this machine remembers it, as
            // what it sent is kept. Only to read it. By a name it had before it was renamed, too.
            let (address, key) = match live {
                Some(l) => (self.addr(&l.name), Some(l.reg.key.clone())),
                None => {
                    let name = from.rsplit_once('/').map_or(from, |(_, n)| n);
                    let renamed =
                        g.store.renamed_from(name)?.map(|k| g.store.session_by_key(&k)).transpose()?.flatten();
                    match g.store.session_by_key(from)?.or(g.store.session_by_name(name)?).or(renamed) {
                        Some(r) => (self.addr(&r.name), Some(r.key)),
                        None if from == "cli:terminal" => (self.addr("terminal"), None),
                        None => return Err(super::mail::unregistered()),
                    }
                }
            };
            // All it sent, by every name it has gone by: by the session it was sent from, else by these names.
            let mut senders = vec![address];
            if let Some(k) = &key {
                let old = g.store.old_names()?.into_iter().filter(|(_, of)| of == k);
                senders.extend(old.map(|(name, _)| self.addr(&name)));
            }
            match id {
                Some(id) => g
                    .store
                    .record_by_id(id)?
                    .filter(|r| {
                        senders.contains(&r.message.from)
                            || key.is_some() && g.store.sender_session_key(id).ok().flatten() == key
                    })
                    .into_iter()
                    .collect(),
                None => g.store.sent_by_session(&senders, key.as_deref(), 10)?,
            }
        };
        self.mark_reports(&mut records);
        Ok(records)
    }

    /// Fills in, on each record of a message sent from here, whether where it went says how it gets on: this machine,
    /// or a teammate's whose engine reports it (`progress::FEATURE` in its presence; unknown for one whose presence
    /// names it nowhere). By what the network knows, not the daemon's state: reads never wait on `inner`.
    pub fn mark_reports(&self, records: &mut [crate::proto::MessageRecord]) {
        let (mut reporting, mut known) = (HashSet::new(), HashSet::new());
        for r in self.net().map(|n| n.remotes()).unwrap_or_default().into_values() {
            let reports = r.presence.has(crate::progress::FEATURE);
            for s in &r.presence.sessions {
                let at = (s.person.clone(), s.machine.clone());
                if reports {
                    reporting.insert(at.clone());
                }
                known.insert(at);
            }
        }
        for r in records.iter_mut().filter(|r| r.direction == crate::proto::Direction::Outgoing) {
            let here = r.recipient.machine.as_deref().is_none_or(|m| m == self.machine);
            let at = (r.recipient.person.clone(), r.recipient.machine.clone().unwrap_or_default());
            r.reports = if here || reporting.contains(&at) {
                Some(true)
            } else if known.contains(&at) {
                Some(false)
            } else {
                None
            };
        }
    }

    /// Receipt metadata only for the authenticated machine that sent the recorded message.
    pub fn delivery_of(&self, peer: &EndpointId, id: &str) -> (Option<String>, bool, Option<String>) {
        let g = self.inner_briefly();
        let sender = g.store.sender(id).ok().flatten();
        if !sender.is_some_and(|s| !s.outgoing && s.key.as_deref() == Some(&peer.to_string())) {
            return (None, false, None);
        }
        (
            g.store.expect_of(id).ok().flatten(),
            g.store.no_reply_of(id).unwrap_or(false),
            g.store.delivered_session_of(id).ok().flatten(),
        )
    }

    /// What the outbox holds for a machine, of what has waited at least `waited` (see `Store::outbox_for`).
    pub fn outbox_for(&self, id: &EndpointId, waited: Duration) -> Vec<Message> {
        let waited = waited.as_millis() as i64;
        self.inner_briefly().store.outbox_for(&id.to_string(), waited, util::now_ms()).unwrap_or_default()
    }

    pub fn outbox_waited(&self, waited: Duration) {
        let g = self.inner_briefly();
        if self.ensure_active().is_err() {
            return;
        }
        let _ = g.store.outbox_waited(waited.as_millis() as i64);
    }

    pub fn outbox_done(&self, id: &str, state: &str, note: &str) {
        let g = self.inner_briefly();
        if self.ensure_active().is_err() {
            return;
        }
        let _ = g.store.outbox_done(id, state, note);
    }

    /// Where the bytes of files on their way are kept, by their hash (`files`).
    pub fn blobs(&self) -> std::path::PathBuf {
        self.inner_briefly().store.blobs()
    }

    /// The bytes by `hash` of a file a message waiting in the outbox for the machine `id` names, or a board event in
    /// the current team names: only its machine (or an active team member for board files) is given them.
    pub fn outbox_blob(&self, id: &EndpointId, hash: &str) -> Option<std::path::PathBuf> {
        let g = self.inner_briefly();
        let named = g.store.outbox_names(&id.to_string(), hash).unwrap_or(false)
            || g.team
                .as_ref()
                .is_some_and(|t| t.is_active(id) && g.store.board_names_blob(&t.id, hash).unwrap_or(false));
        named.then(|| crate::files::blob(&g.store.blobs(), hash))
    }

    /// Whether a message with this id is on record here already: one sent again, whose files needn't be fetched again.
    pub fn recorded(&self, id: &str) -> bool {
        self.inner_briefly().store.has(id).unwrap_or(false)
    }

    /// Whether `bytes` more of files would be taken from the machine `id` now, or what its machine is told instead
    /// (`files::Quota`).
    pub fn files_fit(&self, id: &EndpointId, bytes: usize) -> Result<(), String> {
        let Some(sender) = self.team_state().and_then(|t| t.member(id).map(|m| m.person.clone())) else {
            return Err("queued: not a team member".into());
        };
        let mut g = self.inner_briefly();
        let kept = g.store.files_kept().map_err(|e| format!("{e:#}"))?;
        let from_sender = g.store.files_kept_from(&sender).map_err(|e| format!("{e:#}"))?;
        g.quota
            .fits(&sender, bytes, kept, from_sender, std::time::Instant::now())
            .map_err(|why| format!("queued: {} can't take these files now ({why}); retrying later", self.machine))
    }

    /// `bytes` of files were fetched from the machine `id`, whatever becomes of their message.
    pub fn files_took(&self, id: &EndpointId, bytes: usize) {
        if let Some(sender) = self.team_state().and_then(|t| t.member(id).map(|m| m.person.clone())) {
            self.inner_briefly().quota.took(&sender, bytes, std::time::Instant::now());
        }
    }

    /// Takes in a teammate's copy of the team state, passing it on if it taught us something.
    pub fn merge_state(self: &Arc<Self>, other: &TeamState) {
        let me = self.key.public();
        let (state, removed, gone, relay_changed) = {
            let mut g = self.lock_inner();
            if self.ensure_active().is_err() {
                return;
            }
            let Some(team) = g.team.as_mut() else { return };
            let relay = team.meta.body.relay.clone();
            let before: HashSet<EndpointId> = team.active().map(|m| m.endpoint).collect();
            match team.merge(other) {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => return log(&format!("ignoring team state: {e:#}")),
            }
            let after: HashSet<EndpointId> = team.active().map(|m| m.endpoint).collect();
            let state = team.clone();
            let relay_changed = state.meta.body.relay != relay;
            let gone = !after.contains(&me);
            // Removed: what came with the news (a team link that replaced the one this machine knew, from a teammate
            // on an older build) is never written here, not even to the database's log.
            if !gone {
                let _ = self.save_team(&g);
            }
            (state, before.difference(&after).copied().collect::<Vec<_>>(), gone, relay_changed)
        };
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state) });
            for id in &removed {
                net.disconnect(id);
            }
            net.dial_now();
        }
        if gone {
            log("this machine was removed from the team");
            let mut g = self.lock_inner();
            if self.ensure_active().is_err() {
                return;
            }
            g.team = None;
            let _ = self.save_team(&g);
            let _ = g.store.delete_prefix("presence:");
            let _ = g.store.scrub();
            drop(g);
            self.restart_soon();
        } else if relay_changed {
            log("the team's relay changed; restarting to use it");
            self.restart_soon();
        }
    }

    /// Someone presented an invite (on the join protocol).
    pub fn redeem(self: &Arc<Self>, joiner: EndpointId, req: &JoinRequest) -> Result<TeamState> {
        // Signed in to Reason: the name is the one Reason gave. (Expiry doesn't decide who joins: peers don't check it.)
        let proof = req.proof.as_deref().map(|p| proof::verify_ignoring_expiry(p, &joiner)).transpose()?;
        let person = proof.as_ref().map_or_else(|| util::slug(&req.person), |p| p.name.clone());
        let machine = util::slug(&req.machine);
        if person.is_empty() || machine.is_empty() {
            bail!("a name needs letters or digits");
        }
        let state = {
            let mut g = self.lock_inner();
            self.ensure_active()?;
            let team = g.team.as_mut().ok_or_else(|| anyhow!("this machine is not in a team any more"))?;
            if !req.team.is_empty() && req.team != team.id {
                bail!("this invite is for a different team");
            }
            team.redeem(&self.key, &req.secret, &person, joiner, proof.as_ref(), req.owner_only)?;
            if let Some(p) = &req.proof {
                team.attest(&joiner, p);
            }
            team.put_member(&self.key, joiner, &person, &machine, true);
            let state = team.clone();
            self.save_team(&g)?;
            state
        };
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state.clone()) });
            net.dial_now();
        }
        Ok(state)
    }

    /// Starts a team on our default relay, or the given self-hosted relay.
    pub(super) async fn create_team(
        self: &Arc<Self>,
        name: &str,
        person: &str,
        written: &str,
        relay: Option<String>,
        proof: Option<String>,
    ) -> Result<TeamInfo> {
        if let Some(t) = self.team_state() {
            bail!("already in team '{}'; run `{CLI} leave` first", t.shown_name());
        }
        let checked = proof.as_deref().map(|p| proof::verify(p, &self.key.public())).transpose()?;
        let name = name.trim();
        let person = checked.map_or_else(|| crate::pinyin::name(person), |p| p.name);
        if name.is_empty() || person.is_empty() {
            bail!("the team and your name need letters or digits");
        }
        if let Some(why) = util::nickname_problem_as(written, &person) {
            bail!("{why}");
        }
        let mut state = TeamState::found(name, &person, &self.machine, &self.key);
        if let Some(p) = &proof {
            state.attest(&self.key.public(), p);
        }
        if let Some(u) = &relay {
            net::check_relay_for(self.key.clone(), u, &self.route_file()).await?;
            state.set_relay(&self.key, relay.clone());
        }
        let relay = state.meta.body.relay.clone();
        {
            let mut g = self.lock_inner();
            g.team = Some(state);
            self.save_team(&g)?;
        }
        self.become_person(&person, written)?;
        self.restart_soon();
        Ok(TeamInfo {
            id: self.team_id().unwrap_or_default(),
            name: name.into(),
            team_name: name.into(),
            relay,
            relay_connected: None,
            person,
            machine: self.machine.clone(),
            machines: Vec::new(),
            features: vec![crate::files::FEATURE.into(), RELAY_SEND_FEATURE.into()],
            messages: Vec::new(),
            udp: None,
        })
    }

    /// Joins with an invite code (`plum-tiger-lake-orbit`) or a team link (`rn1-…`, or an older `tincan1…`).
    pub(super) async fn join_team(
        self: &Arc<Self>,
        invite_text: &str,
        person: &str,
        written: &str,
        proof: Option<String>,
        expected_team: Option<&str>,
    ) -> Result<TeamInfo> {
        // A proof that doesn't verify here won't anywhere: say so before leaving anything.
        let checked = proof.as_deref().map(|p| proof::verify(p, &self.key.public())).transpose()?;
        // Fetch and decrypt before stopping the current network or changing its state.
        let invite_text = join_link::resolve(invite_text).await?;
        if let Some(expected) = expected_team {
            let ticket = Ticket::decode(&invite_text)
                .map_err(|_| anyhow!("bound enrollment requires a full invitation ticket"))?;
            if ticket.team != expected {
                bail!("this invitation does not belong to the expected team");
            }
        }
        sign_in_needs_a_link(&invite_text, proof.as_deref())?;
        let person = checked.map_or_else(|| person.to_string(), |p| p.name);
        let mut solo = false;
        if let Some(t) = self.team_state() {
            let me = self.key.public();
            let mut others: Vec<String> = t.active().filter(|m| m.endpoint != me).map(|m| m.person.clone()).collect();
            others.dedup();
            if !others.is_empty() {
                bail!(
                    "already in team '{}' (with {}). To switch, run `{CLI} leave`, then join again",
                    t.shown_name(),
                    others.join(", ")
                );
            }
            // A team of one that nobody joined: switching loses nothing. It stays until the join succeeds.
            solo = true;
            let _one = self.net_lock.lock().await;
            self.stop_net_now().await;
        }
        let res = self.join_with(&invite_text, &person, written, proof).await;
        if let Err(e) = &res {
            log(&format!("couldn't join: {e:#}"));
            if solo {
                let _ = self.start_net().await;
            }
        }
        res
    }

    async fn join_with(
        self: &Arc<Self>,
        invite_text: &str,
        person: &str,
        written: &str,
        proof: Option<String>,
    ) -> Result<TeamInfo> {
        let person = crate::pinyin::name(person);
        if person.is_empty() {
            bail!("your name needs letters or digits");
        }
        if let Some(why) = util::nickname_problem_as(written, &person) {
            bail!("{why}");
        }
        // A code points at the key the inviting machine listens on for it; a ticket lists machines.
        let (team, secret, relay, peers) = match invite::normalize(invite_text) {
            Some(code) => {
                (String::new(), invite::secret(&code), None, vec![EndpointAddr::new(invite::key(&code).public())])
            }
            None if Ticket::is_ticket(invite_text) => {
                let t = Ticket::decode(invite_text)?;
                let addrs = t.addrs();
                (t.team, t.secret, t.relay, addrs)
            }
            None => bail!("that's not an invite: paste the team link or a one-time invite link"),
        };
        let (endpoint, relays) =
            net::bind_settled_for(self.key.clone(), relay.as_deref(), self.cfg().lan(), &self.route_file()).await?;
        let req = JoinRequest {
            team: team.clone(),
            secret,
            person: person.clone(),
            machine: self.machine.clone(),
            proof: proof.clone(),
            owner_only: proof.is_some(),
        };
        // Another computer of an account that holds a name is best let in by one of that person's own machines, which
        // every build takes: ask for that first, and once more shortly if a machine on the link couldn't be reached (it
        // may be theirs, not found yet). Else any machine of this build lets it in on its proof, which builds before
        // proofs don't take.
        let same_account = |r: &Result<_>| matches!(r, Err(e) if e.to_string().contains(team::SAME_ACCOUNT));
        let mut tried = net::join(&endpoint, &relays, &peers, &req).await;
        if same_account(&tried.result) && tried.unreachable {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let again = net::join(&endpoint, &relays, &peers, &req).await;
            if again.result.is_ok() {
                tried = again;
            }
        }
        let res = match tried.result {
            Err(e) if e.to_string().contains(team::SAME_ACCOUNT) => {
                let any = JoinRequest { owner_only: false, ..req };
                net::join(&endpoint, &relays, &peers, &any)
                    .await
                    .result
                    .map_err(|again| if taken(&again) { e } else { again })
            }
            r => r,
        };
        endpoint.close().await;
        let (state, by) = res?;
        let mut state = TeamState::verified(&state)?;
        let who =
            state.member(&by).map_or_else(|| by.fmt_short().to_string(), |m| format!("{} on {}", m.person, m.machine));
        log(&format!("joined team {} as {person}: let in by {who}", state.shown_name()));
        let me = self.key.public();
        // A ticket names the team; a code can't (whoever answers on the code's key knows the code, so could make up a
        // team), which is why a sign-in joins only with a link.
        if (!team.is_empty() && state.id != team) || !state.is_active(&me) {
            bail!("the team did not add this machine");
        }
        state.migrate_relay(&self.key);
        // An inviting machine from before sign-in proofs passes ours over: it goes out with this machine's state.
        if let Some(p) = &proof {
            state.attest(&me, p);
        }
        let info = TeamInfo {
            id: state.id.clone(),
            name: state.shown_name(),
            team_name: state.shown_name(),
            relay: state.meta.body.relay.clone(),
            relay_connected: None,
            person: person.clone(),
            machine: self.machine.clone(),
            machines: Vec::new(),
            features: vec![crate::files::FEATURE.into(), RELAY_SEND_FEATURE.into()],
            messages: Vec::new(),
            udp: None,
        };
        {
            let mut g = self.lock_inner();
            g.team = Some(state);
            self.save_team(&g)?;
        }
        self.become_person(&person, written)?;
        self.restart_soon();
        Ok(info)
    }

    /// Attaches (or refreshes) this machine's Reason sign-in proof, for its teammates to check.
    pub(super) fn attach_proof(self: &Arc<Self>, jws: &str) -> Result<String> {
        let me = self.key.public();
        let p = proof::verify(jws, &me)?;
        let state = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team yet: run `{CLI}`"))?;
            let person = team.member(&me).map(|m| m.person.clone()).unwrap_or_default();
            if p.name != person {
                bail!("this proof is for {}, but this machine is {person} in the team", p.name);
            }
            team.attest(&me, jws);
            let state = team.clone();
            self.save_team(&g)?;
            state
        };
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state) });
        }
        let days = (p.exp - util::now_ms() / 1000) / 86_400;
        Ok(format!("{} on {} is verified, for {days} more days.", p.name, self.machine))
    }

    /// Keeps `person`, the name the team has, as this machine's, and `written` beside it as their nickname where it is
    /// one (`陈汉斌` for `chen-han-bin`, `老陈`), for teammates to see and find (`Config::name_as`); never one naming
    /// another's account (`util::names_another`), which teammates wouldn't show.
    fn become_person(&self, person: &str, written: &str) -> Result<()> {
        let mut cfg = Config::load_at(&self.state.config())
            .map_err(|e| anyhow!("fix {} first: {e}", self.state.config().display()))?;
        cfg.name_as(person, written);
        let people = self.team_state().map(|t| t.people()).unwrap_or_default();
        if cfg.person_name.as_deref().is_some_and(|n| util::names_another(n, person, &people).is_some()) {
            cfg.person_name = None;
        }
        let _g = self.lock_inner();
        self.ensure_active()?;
        cfg.save_at(&self.state.config())
    }

    /// This machine's person's nickname: with `name`, set first (empty: none), where it can be one
    /// (`config::checked_person_name`; else why not). Teammates get it with this machine's presence, on its project
    /// rows, at once.
    pub(super) fn display_name(&self, name: Option<String>) -> Result<NameInfo> {
        if let Some(name) = name {
            let people = self.team_state().map(|t| t.people()).unwrap_or_default();
            let kept = crate::config::checked_person_name(&name, &self.person, &people)?;
            Config::load_strict().map_err(|e| anyhow!("fix {} first: {e}", crate::paths::config().display()))?;
            crate::config::set_person_name(kept.as_deref())?;
            self.reload_config();
        }
        Ok(NameInfo { person: self.person.clone(), name: self.cfg().person_name(&self.person) })
    }

    /// Makes an invite: a code (this machine listens for it until it is used or expires) and the equivalent
    /// long ticket (which any teammate's machine can redeem).
    pub(super) async fn invite(&self, me: bool, hours: u64) -> Result<InviteInfo> {
        // Made on the network that runs once a swap under way is done, and listened for there.
        let _one = self.net_lock.lock().await;
        let net =
            self.net().ok_or_else(|| anyhow!("not connected to a team yet (run `{CLI} init` or `{CLI} join`)"))?;
        net.online(Duration::from_secs(5)).await;
        let hours = hours.clamp(1, 24 * 30);
        let code = invite::generate();
        let secret = invite::secret(&code);
        let expires = util::now_ms() + hours as i64 * 3_600_000;
        let (state, ticket) = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team"))?;
            team.prune_invites();
            team.invite(&self.key, &secret, hours, me.then(|| self.person.clone()));
            let ticket = self.ticket(team, secret);
            let state = team.clone();
            self.save_team(&g)?;
            if state.meta.body.relay.is_none() {
                g.store.set(&format!("code:{code}"), &expires.to_string())?;
            }
            (state, ticket)
        };
        let relay = state.meta.body.relay.clone();
        net.broadcast(&Wire::State { state: Box::new(state) });
        // A short HTTPS link lets an own-relay team join without n0's address lookup.
        if let Some(relay) = relay.as_deref() {
            let encoded = ticket.encode();
            let published = self.publish_join_link(relay, &encoded).await;
            let g = self.lock_inner();
            self.ensure_active()?;
            if !g.team.as_ref().is_some_and(|team| {
                team.id == ticket.team
                    && team.meta.body.relay == ticket.relay
                    && team.is_active(&self.key.public())
                    && team.invite_unused(&ticket.secret)
            }) {
                bail!("the team or invite changed while creating this link; ask for another invite");
            }
            let code = published.map_or_else(|| crate::network::invite::join_url(&encoded), |p| p.url);
            return Ok(InviteInfo { code, ticket: encoded, hours });
        }
        net.listen_invite(invite::key(&code), expires, relay.as_deref(), self.cfg().lan()).await?;
        Ok(InviteInfo { code, ticket: ticket.encode(), hours })
    }

    /// A ticket for `secret`: this machine first, then a few teammates, so whoever is online can let them in.
    fn ticket(&self, team: &TeamState, secret: String) -> Ticket {
        let me = self.key.public();
        let online = |id: &EndpointId| self.net().is_some_and(|n| n.is_online(id));
        let mut others: Vec<EndpointId> = team.active().map(|m| m.endpoint).filter(|e| *e != me).collect();
        others.sort_by_key(|id| !online(id));
        let peers = std::iter::once(me).chain(others.into_iter().take(2)).collect();
        let here = self.net().map(|n| n.addr());
        Ticket {
            team: team.id.clone(),
            name: team.name().into(),
            secret,
            relay: team.meta.body.relay.clone(),
            hint_relay: here.as_ref().and_then(|a| a.relay_urls().next().map(|u| u.to_string())),
            // Private addresses are what helps (same LAN, no internet); public ones are found anyway.
            hint_ips: here.map(|a| a.ip_addrs().filter(|s| is_private(s.ip())).copied().collect()).unwrap_or_default(),
            peers,
        }
    }

    /// The team link (`new`: replace it first, so the old one stops working).
    pub(super) async fn link(self: &Arc<Self>, new: bool) -> Result<LinkInfo> {
        if let Some(net) = self.net() {
            net.online(Duration::from_secs(5)).await;
        }
        let state = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team yet: run `{CLI}`"))?;
            if new || team.link_secret().is_none() {
                team.new_link(&self.key);
            }
            let state = team.clone();
            self.save_team(&g)?;
            state
        };
        if new && let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state.clone()) });
        }
        let secret = state.link_secret().expect("just made").to_string();
        let ticket = self.ticket(&state, secret).encode();
        let cached = cached_team_link(&self.lock_inner(), &ticket);
        let published = match state.meta.body.relay.as_deref() {
            Some(relay) if cached.as_ref().is_none_or(|link| link.should_refresh()) => {
                self.publish_join_link(relay, &ticket).await
            }
            _ => None,
        };
        // A rotation or relay change may arrive during the HTTP request. Return the current link,
        // and never store a publication for an earlier team secret.
        let g = self.lock_inner();
        self.ensure_active()?;
        let mut current = self.team_link(&g).ok_or_else(|| anyhow!("not in a team yet: run `{CLI}`"))?;
        if let Some(published) = published.filter(|p| p.usable_for(&current.ticket)) {
            if g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published)?).is_err() {
                log("couldn't cache the short team link");
            }
            current.url = published.url;
        }
        Ok(current)
    }

    /// The team link as it is now, without making one (for `list_team`).
    pub(super) fn current_link(&self) -> Option<String> {
        self.team_link(&self.lock_inner()).map(|link| link.url)
    }

    fn team_link(&self, g: &Inner) -> Option<LinkInfo> {
        let state = g.team.as_ref()?;
        let secret = state.link_secret()?.to_string();
        let ticket = self.ticket(state, secret).encode();
        let url = cached_team_link(g, &ticket).map_or_else(|| crate::network::invite::join_url(&ticket), |p| p.url);
        Some(LinkInfo { team: state.shown_name(), url, ticket })
    }

    async fn publish_join_link(&self, relay: &str, ticket: &str) -> Option<join_link::Published> {
        match join_link::publish(relay, ticket).await {
            Ok(published) => Some(published),
            Err(_) => {
                log("short invite service unavailable");
                None
            }
        }
    }

    pub(super) fn team_info(&self) -> Result<TeamInfo> {
        let team = self
            .team_state()
            .ok_or_else(|| anyhow!("not in a team yet: `{CLI} init <team>` or `{CLI} join <invite>`"))?;
        Ok(TeamInfo {
            id: team.id.clone(),
            name: team.shown_name(),
            team_name: team.shown_name(),
            relay: team.meta.body.relay.clone(),
            relay_connected: self.net().map(|n| n.relay_connected()),
            person: self.person.clone(),
            machine: self.machine.clone(),
            machines: self.machines(),
            features: vec![crate::files::FEATURE.into(), RELAY_SEND_FEATURE.into()],
            messages: self.lock_inner().store.counts(util::now_ms()).unwrap_or_default(),
            udp: self.net().map(|n| n.udp()),
        })
    }

    /// Every team machine with how it is reached; just this one when not in a team.
    pub(super) fn machines(&self) -> Vec<MachineInfo> {
        let me = self.key.public();
        let here = MachineInfo {
            person: self.person.clone(),
            machine: self.machine.clone(),
            endpoint: me.to_string(),
            is_me: true,
            online: true,
            link: None,
            rtt_ms: None,
            last_seen: None,
            verified: false,
            has_proof: false,
            desk: false,
            label: None,
        };
        let (Some(team), net) = (self.team_state(), self.net()) else { return vec![here] };
        let verified = team.verified_people();
        let remotes = net.as_ref().map(|n| n.remotes()).unwrap_or_default();
        let mut out =
            vec![MachineInfo { verified: verified.contains_key(&here.person), has_proof: team.has_proof(&me), ..here }];
        for m in team.active().filter(|m| m.endpoint != me) {
            let link = net.as_ref().and_then(|n| n.link_info(&m.endpoint));
            out.push(MachineInfo {
                person: m.person.clone(),
                machine: m.machine.clone(),
                endpoint: m.endpoint.to_string(),
                is_me: false,
                online: net.as_ref().is_some_and(|n| n.is_online(&m.endpoint)),
                link: link.as_ref().map(|l| if l.relay { "relay" } else { "direct" }.to_string()),
                rtt_ms: link.map(|l| l.rtt_ms),
                last_seen: remotes.get(&m.endpoint).map(|r| r.last_seen).filter(|t| *t > 0),
                verified: verified.contains_key(&m.person),
                has_proof: team.has_proof(&m.endpoint),
                desk: false,
                label: None,
            });
        }
        out[1..].sort_by(|a, b| (&a.person, &a.machine).cmp(&(&b.person, &b.machine)));
        out
    }

    pub(super) fn remove(self: &Arc<Self>, who: &str) -> Result<String> {
        let me = self.key.public();
        let (state, removed) = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team"))?;
            // `person`, `person/machine`, a machine name, or the start of a machine's key.
            let hits: Vec<(EndpointId, String, String)> = team
                .active()
                .filter(|m| match who.split_once('/') {
                    Some((p, mach)) => m.person == p && m.machine == mach,
                    None => {
                        m.person == who
                            || m.machine == who
                            || (who.len() >= 6 && m.endpoint.to_string().starts_with(who))
                    }
                })
                .map(|m| (m.endpoint, m.person.clone(), m.machine.clone()))
                .collect();
            if hits.is_empty() {
                bail!("no person or machine called '{who}' in the team");
            }
            let people: HashSet<&String> = hits.iter().map(|h| &h.1).collect();
            if people.len() > 1 && !team.people().iter().any(|p| p == who) {
                let opts: Vec<String> = hits.iter().map(|h| format!("{}/{}", h.1, h.2)).collect();
                bail!("'{who}' matches machines of several people; say which: {}", opts.join(", "));
            }
            if hits.iter().any(|h| h.0 == me) {
                bail!("that includes this machine; use `{CLI} leave` instead");
            }
            for (id, person, machine) in &hits {
                team.put_member(&self.key, *id, person, machine, false);
            }
            // They knew the team link; make a new one.
            team.new_link(&self.key);
            let state = team.clone();
            self.save_team(&g)?;
            (state, hits)
        };
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state) });
            for (id, ..) in &removed {
                net.disconnect(id);
            }
        }
        let names: Vec<String> = removed.iter().map(|(_, p, m)| format!("{p} on {m}")).collect();
        Ok(format!("Removed {}. The team link changed too (`{CLI} link` shows the new one).", names.join(", ")))
    }

    pub(super) async fn leave(self: &Arc<Self>, force: bool) -> Result<String> {
        let me = self.key.public();
        let anyone = self.net().is_some_and(|n| self.peer_ids().iter().any(|p| n.is_online(p)));
        if !anyone && !self.peer_ids().is_empty() && !force {
            bail!(
                "no teammate is online to hear that this machine left. Try again when one is, or use --force (they'll \
                 need to `{CLI} remove` it then)"
            );
        }
        let state = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team"))?;
            team.put_member(&self.key, me, &self.person, &self.machine, false);
            team.clone()
        };
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state.clone()) });
            // Give the news a moment to reach teammates.
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        {
            let mut g = self.lock_inner();
            g.team = None;
            self.save_team(&g)?;
            g.store.delete_prefix("presence:")?;
        }
        self.restart_soon();
        Ok(format!("Left team {}.", state.shown_name()))
    }

    pub(super) async fn set_relay(self: &Arc<Self>, url: Option<String>) -> Result<String> {
        // `default` is one relay with nothing to fall back to, so it is checked like any other.
        let relay = crate::network::relay::setting(url.as_deref()).to_string();
        net::check_relay_for(self.key.clone(), &relay, &self.route_file()).await?;
        let state = {
            let mut g = self.lock_inner();
            let team = g.team.as_mut().ok_or_else(|| anyhow!("not in a team"))?;
            team.set_relay(&self.key, Some(relay.clone()));
            let state = team.clone();
            self.save_team(&g)?;
            state
        };
        let me = self.key.public();
        let online = |id: &EndpointId| self.net().is_some_and(|n| n.is_online(id));
        let away: Vec<String> = state
            .active()
            .filter(|m| m.endpoint != me && !online(&m.endpoint))
            .map(|m| format!("{}/{}", m.person, m.machine))
            .collect();
        if let Some(net) = self.net() {
            net.broadcast(&Wire::State { state: Box::new(state) });
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        self.restart_soon();
        let now = format!("The team now uses relay {relay}.");
        let cmd = if relay == crate::network::relay::DEFAULT {
            format!("{CLI} relay default")
        } else {
            format!("{CLI} relay {relay}")
        };
        let mut out = format!("{now} Team links from before stop working: `{CLI} link` shows the new one.");
        // A machine that is off can't hear about it, and won't find the team where it looks when it's back.
        if !away.is_empty() {
            out += &format!(
                "\nOffline now: {}. When back, each needs `{cmd}` too, unless it already uses that relay.",
                away.join(", ")
            );
        }
        Ok(out)
    }
}

fn cached_team_link(g: &Inner, ticket: &str) -> Option<join_link::Published> {
    let cached = g.store.get(SHORT_TEAM_LINK).ok()??;
    let published: join_link::Published = serde_json::from_str(&cached).ok()?;
    published.usable_for(ticket).then_some(published)
}

/// The name is someone else's in the team (as every build says it).
pub fn taken(e: &anyhow::Error) -> bool {
    e.to_string().contains("is already in this team")
}

/// A sign-in proof goes with a team link, never a four-word code: a code can't show the joiner which team answers it.
fn sign_in_needs_a_link(invite_text: &str, proof: Option<&str>) -> Result<()> {
    if proof.is_some() && invite::normalize(invite_text).is_some() {
        bail!("signing in joins a team with its link, not a four-word code: ask for the team link");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn default_teams_name_our_relay_in_tickets_and_reuse_its_short_links() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let team = TeamState::found("solo", &d.person, &d.machine, &d.key);
        let ticket = d.ticket(&team, team.link_secret().unwrap().into());
        assert_eq!(ticket.relay.as_deref(), Some(crate::network::relay::DEFAULT));
        let encoded = ticket.encode();
        let published = join_link::Published {
            ticket: encoded.clone(),
            url: format!("{}/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA", crate::network::relay::DEFAULT),
            expires_at: util::now_ms() / 1000 + 1800,
            refresh_at: util::now_ms() / 1000 + 1620,
        };
        {
            let mut g = d.inner.lock().unwrap();
            g.team = Some(team);
            assert_eq!(d.team_link(&g).unwrap().url, crate::network::invite::join_url(&encoded));
            g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published).unwrap()).unwrap();
        }
        assert_eq!(d.current_link().as_deref(), Some(published.url.as_str()));
        let link = tokio::time::timeout(Duration::from_secs(1), d.link(false))
            .await
            .expect("a current default-relay publication must not make an HTTP request")
            .unwrap();
        assert_eq!(link.url, published.url);
        assert_eq!(Ticket::decode(&link.ticket).unwrap().relay, ticket.relay);
    }

    #[tokio::test]
    async fn a_bound_join_rejects_another_team_before_stopping_or_writing_the_current_node() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let team = TeamState::found("solo", &d.person, &d.machine, &d.key);
        let ticket = d.ticket(&team, "ab".repeat(16)).encode();
        let team_id = team.id.clone();
        d.lock_inner().team = Some(team);
        let _network = d.net_lock.lock().await;
        let request = |expected: &str, ticket: &str| {
            serde_json::from_value(serde_json::json!({
                "op":"join", "ticket":ticket, "person":d.person, "expected_team":expected
            }))
            .unwrap()
        };
        let wrong =
            tokio::time::timeout(Duration::from_millis(300), d.handle(1, request("another-team", &ticket))).await;
        assert!(wrong.is_ok(), "an expected-team mismatch must be refused before waiting to stop the current network");
        assert!(wrong.unwrap().unwrap_err().to_string().contains("expected team"));
        assert_eq!(d.team_id().as_deref(), Some(team_id.as_str()));
        let short = crate::network::invite::generate();
        let short = d.handle(1, request(&team_id, &short)).await.unwrap_err();
        assert!(short.to_string().contains("full invitation ticket"));
        let correct = tokio::time::timeout(Duration::from_millis(50), d.handle(1, request(&team_id, &ticket))).await;
        assert!(correct.is_err(), "the correct ticket passes validation and may proceed to the network lock");
        assert_eq!(d.team_id().as_deref(), Some(team_id.as_str()));
    }

    #[tokio::test]
    async fn a_short_link_is_resolved_before_stopping_the_current_network() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let team = TeamState::found("solo", &d.person, &d.machine, &d.key);
        let team_id = team.id.clone();
        d.inner.lock().unwrap().team = Some(team);
        let (url, lookup) = crate::network::http::tests::serve("404 Not Found", vec![]).await;
        let url = format!("{}/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA", url.trim_end_matches("/invites"));
        // Stopping a solo team's network would need this lock. Resolving a broken invitation must not wait for it.
        let _network = d.net_lock.lock().await;
        // Allow the HTTP request's 10-second deadline to finish even on a busy runner.
        let result = tokio::time::timeout(Duration::from_secs(15), d.join_team(&url, "alice", "Alice", None, None))
            .await
            .expect("a failed invite lookup must finish before trying to stop the network");
        assert!(result.unwrap_err().to_string().contains("expired or was removed"));
        assert_eq!(d.team_id().as_deref(), Some(team_id.as_str()));
        lookup.await.unwrap();
    }

    #[tokio::test]
    async fn team_links_reuse_only_a_current_unexpired_publication() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let relay = format!("http://{}", listener.local_addr().unwrap());
        let mut team = TeamState::found("solo", &d.person, &d.machine, &d.key);
        team.set_relay(&d.key, Some(relay.clone()));
        let ticket = d.ticket(&team, team.link_secret().unwrap().into()).encode();
        let mut published = join_link::Published {
            ticket,
            url: format!("{relay}/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA"),
            expires_at: util::now_ms() / 1000 + 1800,
            refresh_at: util::now_ms() / 1000 + 1620,
        };
        {
            let mut g = d.inner.lock().unwrap();
            g.team = Some(team);
            g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published).unwrap()).unwrap();
        }
        assert_eq!(d.current_link().as_deref(), Some(published.url.as_str()));
        let reused = tokio::time::timeout(Duration::from_secs(1), d.link(false))
            .await
            .expect("a valid cached link must not contact the invite service")
            .unwrap();
        assert_eq!(reused.url, published.url);
        listener.set_nonblocking(true).unwrap();
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        {
            let mut g = d.inner.lock().unwrap();
            g.team.as_mut().unwrap().new_link(&d.key);
        }
        assert!(d.current_link().unwrap().starts_with("https://relay.maxgent.cc/join/#rn1-"));
        {
            let g = d.inner.lock().unwrap();
            let current = g.team.as_ref().unwrap();
            published.ticket = d.ticket(current, current.link_secret().unwrap().into()).encode();
            published.expires_at = util::now_ms() / 1000 + 60;
            published.refresh_at = util::now_ms() / 1000;
            g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published).unwrap()).unwrap();
        }
        assert_eq!(d.current_link().as_deref(), Some(published.url.as_str()));
        {
            let g = d.inner.lock().unwrap();
            published.expires_at = util::now_ms() / 1000;
            g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published).unwrap()).unwrap();
        }
        assert!(d.current_link().unwrap().starts_with("https://relay.maxgent.cc/join/#rn1-"));
        {
            let mut g = d.inner.lock().unwrap();
            published.expires_at = util::now_ms() / 1000 + 7200;
            g.store.set(SHORT_TEAM_LINK, &serde_json::to_string(&published).unwrap()).unwrap();
            g.team.as_mut().unwrap().set_relay(&d.key, Some("https://other.example.com".into()));
        }
        assert!(d.current_link().unwrap().starts_with("https://relay.maxgent.cc/join/#rn1-"));
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_valid_links_including_older_caches() {
        for legacy_cache in [false, true] {
            let (url, lookup) = crate::network::http::tests::serve("503 Unavailable", vec![]).await;
            let relay = url.trim_end_matches("/invites");
            let d = Arc::new(super::super::test_daemon(Config::default()));
            let mut team = TeamState::found("solo", &d.person, &d.machine, &d.key);
            team.set_relay(&d.key, Some(relay.into()));
            let published = join_link::Published {
                ticket: d.ticket(&team, team.link_secret().unwrap().into()).encode(),
                url: format!("{relay}/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA"),
                expires_at: util::now_ms() / 1000 + 60,
                refresh_at: util::now_ms() / 1000,
            };
            let mut cached = serde_json::to_value(&published).unwrap();
            if legacy_cache {
                cached.as_object_mut().unwrap().remove("refresh_at");
            }
            {
                let mut g = d.inner.lock().unwrap();
                g.team = Some(team);
                g.store.set(SHORT_TEAM_LINK, &cached.to_string()).unwrap();
            }
            assert_eq!(d.current_link().as_deref(), Some(published.url.as_str()));
            assert_eq!(d.link(false).await.unwrap().url, published.url);
            assert_eq!(d.current_link().as_deref(), Some(published.url.as_str()));
            let request = tokio::time::timeout(Duration::from_secs(15), lookup)
                .await
                .expect("an expiring or older cached link must try to refresh")
                .unwrap();
            assert!(request.starts_with(b"POST /invites HTTP/1.1\r\n"));
        }
    }

    /// A task that would run in the meantime on the runtime's only worker: how long it took to.
    fn ping() -> tokio::task::JoinHandle<Duration> {
        let asked = std::time::Instant::now();
        tokio::spawn(async move { asked.elapsed() })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn waiting_for_inner_leaves_the_runtime_to_other_tasks() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let (holder, held) = (d.clone(), std::sync::mpsc::channel());
        let stuck = std::thread::spawn(move || {
            let _g = holder.inner.lock().unwrap();
            held.0.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        held.1.recv().unwrap();
        let waiting = tokio::spawn({
            let d = d.clone();
            async move { drop(d.lock_inner()) }
        });
        // Not the runtime's timer: its only worker would have to drive it.
        std::thread::sleep(Duration::from_millis(50));
        let waited = ping().await.unwrap();
        assert!(waited < Duration::from_secs(1), "{waited:?}");
        waiting.await.unwrap();
        stuck.join().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_write_waiting_on_another_process_leaves_the_runtime_to_other_tasks() {
        let d = Arc::new(super::super::test_daemon(Config::default()));
        let dir = std::env::temp_dir().join(format!("reason-network-db-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("network.db");
        d.inner.lock().unwrap().store = crate::store::Store::open(&db, dir.join("inbox")).unwrap();
        let other = rusqlite::Connection::open(&db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            other.execute_batch("ROLLBACK").unwrap();
        });
        let writing = tokio::spawn({
            let d = d.clone();
            async move { d.lock_inner().store.set("k", "v").unwrap() }
        });
        // Not the runtime's timer: its only worker would have to drive it.
        std::thread::sleep(Duration::from_millis(50));
        let waited = ping().await.unwrap();
        assert!(waited < Duration::from_secs(1), "{waited:?}");
        writing.await.unwrap();
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retried_work_waits_briefly_for_the_database_and_the_rest_as_usual() {
        use crate::store::{BRIEF_LOCK_WAIT, LOCK_WAIT};
        let d = super::super::test_daemon(Config::default());
        assert_eq!(d.inner.lock().unwrap().store.lock_wait(), LOCK_WAIT);
        {
            let g = d.inner_briefly();
            assert_eq!(g.store.lock_wait(), BRIEF_LOCK_WAIT);
        }
        assert_eq!(d.inner.lock().unwrap().store.lock_wait(), LOCK_WAIT);
    }

    #[test]
    fn a_sign_in_never_joins_with_a_code() {
        let code = invite::generate();
        assert!(sign_in_needs_a_link(&code, Some("jws")).unwrap_err().to_string().contains("not a four-word code"));
        assert!(sign_in_needs_a_link(&code.replace('-', " "), Some("jws")).is_err());
        assert!(sign_in_needs_a_link(&code, None).is_ok(), "codes still work without signing in");
        assert!(sign_in_needs_a_link("https://reasonmachines.com/network/join/#rn1-AAAA", Some("jws")).is_ok());
    }
}
