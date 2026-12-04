//! What sending from the prompt box (`crate::at`) asks of this daemon: picks made of what `who` says, whose exact
//! addresses take a message to the project, or the one session, they name.

#[cfg(test)]
mod tests {
    use crate::{at, config::Project, git::GitInfo, proto::*};
    use std::sync::Arc;

    fn project(path: &str) -> Project {
        Project { pick: false, ..Project::at(path) }
    }

    fn codex(key: &str, cwd: &str) -> SessionReg {
        SessionReg { agent: "codex".into(), ..SessionReg::at(key, cwd) }
    }

    #[tokio::test]
    async fn a_pick_here_takes_the_prompt_to_its_project_or_its_session() {
        let cfg = crate::config::Config {
            person: Some("alex".into()),
            projects: vec![project("/work/api"), project("/work/web")],
            ..Default::default()
        };
        let d = Arc::new(super::super::test_daemon(cfg));
        let api = d.register(Some(1), codex("codex:1", "/work/api"), GitInfo::default()).unwrap();
        let web = d.register(Some(2), codex("codex:2", "/work/web"), GitInfo::default()).unwrap();
        let dir = d.who(Some("codex:1".into()), None, true).await.unwrap();
        let picks = at::picks(&dir);
        let project = picks.iter().find(|p| p.project == "web" && p.session.is_none()).unwrap();
        assert_eq!((project.handle.as_str(), project.address.clone()), ("alex-web", format!("alex@{}/web", d.machine)));
        let session = picks.iter().find(|p| p.session.as_deref() == Some(web.name.as_str())).unwrap();
        assert_eq!(session.address, format!("alex@{}/{}", d.machine, web.name));
        // The asking session isn't offered to itself.
        assert!(!picks.iter().any(|p| p.session.as_deref() == Some(api.name.as_str())), "{picks:?}");
        for handle in [&project.handle, &session.handle] {
            let at::Verdict::Send { pick, body, .. } =
                at::read(&format!("@{handle} 接口已经更新"), &picks, &at::Context::default())
            else {
                panic!("@{handle} is a send");
            };
            let r = d.send("codex:1".into(), &pick.address, &body, None, true, false, None, Vec::new()).await.unwrap();
            // The project's only session takes it either way.
            assert_eq!((r.recipients[0].address.as_str(), r.ids.len()), (web.address.as_str(), 1), "{handle}");
        }
    }
}
