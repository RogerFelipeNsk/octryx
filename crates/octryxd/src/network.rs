//! Capacidades efêmeras. Só o ambiente do processo recebe a credencial do proxy.
use crate::sessions::SessionService;
use octryx_adapters::{SandboxSpec, expand_home_path};
use octryx_core::{OctryxConfig, RunId, SandboxProfile, SessionId, SessionRole, TaskId};
use octryx_netproxy::{Credential, DomainRules, NetProxy, ProxyConfig};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone)]
pub(crate) struct Owner {
    pub session: SessionId,
    pub task: Option<TaskId>,
    pub run: Option<RunId>,
    pub role: SessionRole,
    pub workdir: PathBuf,
}

#[derive(Default)]
pub(crate) struct Networks(tokio::sync::Mutex<HashMap<Scope, Weak<Group>>>);
type Scope = (RunId, Vec<String>);
struct Group {
    proxy: NetProxy,
    state: Mutex<State>,
}
struct State {
    domains: Vec<String>,
    members: HashMap<String, (Owner, tokio::sync::watch::Receiver<()>)>,
}
impl Group {
    fn allow(&self, id: &str, domain: String) {
        let mut state = self.state.lock().expect("proxy state");
        if !state.members.contains_key(id) || state.domains.contains(&domain) {
            return;
        }
        let Ok(rules) = DomainRules::new(state.domains.iter().chain([&domain])) else {
            return;
        };
        state.domains.push(domain);
        for member in state.members.keys() {
            self.proxy.update_rules(member, rules.clone());
        }
    }
}
struct Lease {
    group: Arc<Group>,
    id: String,
    credential: Credential,
    _lifetime: tokio::sync::watch::Sender<()>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.group
            .state
            .lock()
            .expect("proxy state")
            .members
            .remove(&self.id);
        self.group.proxy.unregister(&self.id);
    }
}

#[derive(Default)]
pub(crate) struct Runtime {
    lease: Option<Lease>,
    cache: Option<tempfile::TempDir>,
    worker_tmp: Option<tempfile::TempDir>,
    files: Vec<PathBuf>,
}
impl Runtime {
    pub async fn start(
        service: &SessionService,
        cfg: &OctryxConfig,
        owner: Owner,
        os: bool,
        offline: bool,
    ) -> Result<Self, String> {
        let strict = cfg.workflow.is_some() || cfg.policy.sandbox_profile == SandboxProfile::Strict;
        let domains = if strict {
            Some(&cfg.sandbox.strict.domains)
        } else {
            cfg.policy.network_domains.as_ref()
        };
        if !os && domains.is_some() {
            return Err("strict ou network_domains exige sandbox do sistema ativo. Confira octryx sandbox setup e o modo de sandbox do lead.".into());
        }
        let mut runtime = Self::default();
        if strict || cfg.policy.isolate_caches {
            let cache = tempfile::Builder::new()
                .prefix("octryx-cache-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            std::fs::create_dir(cache.path().join("tmp")).map_err(|e| e.to_string())?;
            runtime.cache = Some(cache);
        }
        let fixed = owner
            .run
            .as_ref()
            .map(|r| crate::workspace::managed(&service.inner.data_dir, r))
            .transpose()
            .map_err(|e| e.to_string())?
            .unwrap_or(false);
        let Some(domains) = domains.filter(|d| !offline && !(fixed && d.is_empty())) else {
            return Ok(runtime);
        };
        DomainRules::new(domains).map_err(|e| e.to_string())?;
        let mut groups = service.inner.networks.0.lock().await;
        groups.retain(|_, g| g.strong_count() > 0);
        let scope = owner.run.clone().map(|run| (run, domains.clone()));
        let group = if let Some(g) = scope
            .as_ref()
            .and_then(|run| groups.get(run))
            .and_then(Weak::upgrade)
        {
            g
        } else {
            let (tx, mut rx) = tokio::sync::mpsc::channel(64);
            let proxy = NetProxy::start(
                ProxyConfig::default(),
                Arc::new(move |id, host, port| {
                    let target = if host.contains(':') {
                        format!("[{host}]:{port}")
                    } else {
                        format!("{host}:{port}")
                    };
                    let _ = tx.try_send((id.to_owned(), target));
                }),
            )
            .await
            .map_err(|e| format!("proxy local: {e}"))?;
            let group = Arc::new(Group {
                proxy,
                state: Mutex::new(State {
                    domains: domains.clone(),
                    members: HashMap::new(),
                }),
            });
            if let Some(run) = scope {
                groups.insert(run, Arc::downgrade(&group));
            }
            let weak = Arc::downgrade(&group);
            let daemon = Arc::downgrade(&service.inner);
            let notify = cfg.notify.clone();
            tokio::spawn(async move {
                while let Some((id, target)) = rx.recv().await {
                    if fixed {
                        continue;
                    }
                    let Some((owner, mut lifetime)) = weak.upgrade().and_then(|g| {
                        g.state
                            .lock()
                            .expect("proxy state")
                            .members
                            .get(&id)
                            .cloned()
                    }) else {
                        continue;
                    };
                    let Some(inner) = daemon.upgrade() else { break };
                    let service = SessionService { inner };
                    if let Ok(Some((approval_id, decision))) =
                        service.request_domain(&owner, &target, &notify).await
                    {
                        let weak = weak.clone();
                        let daemon = daemon.clone();
                        tokio::spawn(async move {
                            let result = tokio::select! {
                                result=decision=>result,
                                _=lifetime.changed()=>{
                                    if let Some(inner)=daemon.upgrade(){(SessionService{inner}).cancel_domain(&approval_id).await;}
                                    return;
                                }
                            };
                            if let Ok(result) = result
                                && result.approved
                                && result.decided_by == "human"
                                && let Some(group) = weak.upgrade()
                            {
                                group.allow(&id, target);
                            }
                        });
                    }
                }
            });
            group
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (lifetime, closed) = tokio::sync::watch::channel(());
        let credential = {
            let mut state = group.state.lock().expect("proxy state");
            let rules = DomainRules::new(&state.domains).map_err(|e| e.to_string())?;
            state.members.insert(id.clone(), (owner, closed));
            group.proxy.register(&id, rules)
        };
        runtime.lease = Some(Lease {
            group,
            id,
            credential,
            _lifetime: lifetime,
        });
        Ok(runtime)
    }
    pub fn include_plan(
        &mut self,
        plan: &octryx_adapters::SpawnPlan,
        session: &octryx_adapters::SessionSpec,
        env: &BTreeMap<String, String>,
    ) {
        self.files.extend(
            plan.files
                .iter()
                .filter(|f| f.location == octryx_adapters::FileLocation::SessionDir)
                .map(|f| session.session_dir.join(&f.path)),
        );
        for program in [plan.program.as_str(), &session.octryx_bin.to_string_lossy()] {
            let path = PathBuf::from(crate::sandbox::resolve_program_for_wrapper(
                program,
                env.get("PATH").map(String::as_str),
            ));
            if path.is_absolute() && path.is_file() {
                self.files.push(path);
            }
        }
    }
    pub fn apply_spec(&self, spec: &mut SandboxSpec, cfg: &OctryxConfig) {
        spec.strict =
            cfg.workflow.is_some() || cfg.policy.sandbox_profile == SandboxProfile::Strict;
        if spec.strict {
            spec.strict_read = cfg
                .sandbox
                .strict
                .read
                .iter()
                .map(|p| expand_home_path(p, &spec.home))
                .collect();
            // Um check não recebe as credenciais de autenticação do cliente.
            if cfg.workflow.is_some() && spec.kind == octryx_adapters::SandboxKind::Checks {
                spec.strict_read.clear();
            }
            spec.strict_read.extend(self.files.iter().cloned());
            spec.extra_writable.clear();
            if cfg.workflow.is_none()
                && matches!(
                    spec.kind,
                    octryx_adapters::SandboxKind::Lead | octryx_adapters::SandboxKind::Worker
                )
            {
                spec.extra_writable.extend(
                    cfg.sandbox
                        .strict
                        .write
                        .iter()
                        .map(|p| expand_home_path(p, &spec.home)),
                );
            }
        }
        spec.cache_dir = self.cache.as_ref().map(|d| d.path().to_owned());
        spec.proxy_port = self.lease.as_ref().map(|l| l.group.proxy.port());
    }
    // O dono é o runtime da sessão. A saída do worker libera apenas a pasta criada aqui.
    pub fn prepare_worker_tmp(&mut self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(cache) = &self.cache {
            std::fs::set_permissions(
                cache.path().join("tmp"),
                std::fs::Permissions::from_mode(0o700),
            )?;
        } else if self.worker_tmp.is_none() {
            self.worker_tmp = Some(
                tempfile::Builder::new()
                    .prefix("octryx-worker-")
                    .permissions(std::fs::Permissions::from_mode(0o700))
                    .tempdir()?,
            );
        }
        Ok(())
    }

    pub fn apply_env(&self, env: &mut BTreeMap<String, String>) {
        if let Some(tmp) = &self.worker_tmp {
            env.insert("TMPDIR".into(), tmp.path().display().to_string());
        }
        if let Some(cache) = &self.cache {
            for (name, dir) in [
                ("TMPDIR", "tmp"),
                ("XDG_CACHE_HOME", "xdg"),
                ("CARGO_HOME", "cargo"),
                ("GOCACHE", "go"),
                ("GOMODCACHE", "gomod"),
                ("GRADLE_USER_HOME", "gradle"),
                ("npm_config_cache", "npm"),
                ("PIP_CACHE_DIR", "pip"),
                ("UV_CACHE_DIR", "uv"),
            ] {
                env.insert(name.into(), cache.path().join(dir).display().to_string());
            }
        }
        if let Some(l) = &self.lease {
            let url = format!(
                "http://octryx:{}@127.0.0.1:{}",
                l.credential.as_str(),
                l.group.proxy.port()
            );
            for key in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
                env.insert(key.into(), url.clone());
            }
            for key in ["no_proxy", "NO_PROXY", "ALL_PROXY", "all_proxy"] {
                env.insert(key.into(), String::new());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_bus::{ManualClock, SqliteBus};
    use octryx_core::api::ApprovalDecideParams;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{Duration, timeout};
    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }
    async fn connect(port: u16, token: &str, target: &str) -> String {
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let auth = b64(format!("octryx:{token}").as_bytes());
        tcp.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let mut reply = String::new();
        tcp.read_to_string(&mut reply).await.unwrap();
        reply
    }
    #[tokio::test]
    async fn domain_grant_is_human_scoped_and_ephemeral() {
        timeout(Duration::from_secs(8), async {
            let dir = tempfile::tempdir().unwrap();
            let service = SessionService::new(
                Arc::new(SqliteBus::open(dir.path().join("test.db")).unwrap()),
                Arc::new(ManualClock::new(chrono::Utc::now())),
                dir.path().to_owned(),
            );
            let mut cfg = OctryxConfig::default();
            cfg.notify.command.clear();
            cfg.policy.network_domains = Some(vec![]);
            cfg.policy.isolate_caches = true;
            let owner = Owner {
                session: SessionId::new("s-worker").unwrap(),
                task: None,
                role: SessionRole::Worker,
                run: Some(RunId::new("run-one").unwrap()),
                workdir: dir.path().to_owned(),
            };
            assert!(
                Runtime::start(&service, &cfg, owner.clone(), false, false)
                    .await
                    .is_err()
            );
            let first = Runtime::start(&service, &cfg, owner.clone(), true, false)
                .await
                .unwrap();
            let second = Runtime::start(&service, &cfg, owner.clone(), true, false)
                .await
                .unwrap();
            let other = Runtime::start(
                &service,
                &cfg,
                Owner {
                    run: Some(RunId::new("run-two").unwrap()),
                    ..owner
                },
                true,
                false,
            )
            .await
            .unwrap();
            let mut env = BTreeMap::new();
            first.apply_env(&mut env);
            let path = PathBuf::from(&env["TMPDIR"]);
            assert!(path.is_dir());
            assert!(!path.starts_with(second.cache.as_ref().unwrap().path()));
            let lease = first.lease.as_ref().unwrap();
            let token = lease.credential.as_str().to_owned();
            let port = lease.group.proxy.port();
            assert!(env["HTTPS_PROXY"].contains(&token));
            assert!(token != second.lease.as_ref().unwrap().credential.as_str());
            let target = "blocked.invalid:443";
            assert!(
                connect(port, &token, target)
                    .await
                    .starts_with("HTTP/1.1 403")
            );
            let req = loop {
                if let Some(r) = service.approval_list().await.unwrap().pending.pop() {
                    break r;
                }
                tokio::task::yield_now().await;
            };
            assert_eq!(req.command, target);
            assert!(!serde_json::to_string(&req).unwrap().contains(&token));
            service
                .approval_decide(ApprovalDecideParams {
                    expected_late: None,
                    approval_id: req.approval_id,
                    approve: true,
                    note: None,
                })
                .await
                .unwrap();
            let has_rule = |runtime: &Runtime| {
                runtime
                    .lease
                    .as_ref()
                    .unwrap()
                    .group
                    .state
                    .lock()
                    .unwrap()
                    .domains
                    .contains(&target.to_string())
            };
            while !has_rule(&second) {
                tokio::task::yield_now().await;
            }
            assert!(!has_rule(&other));
            assert!(
                connect(port, &token, "blocked.invalid:8443")
                    .await
                    .starts_with("HTTP/1.1 403")
            );
            while service.approval_list().await.unwrap().pending.is_empty() {
                tokio::task::yield_now().await;
            }
            drop(first);
            while !service.approval_list().await.unwrap().pending.is_empty() {
                tokio::task::yield_now().await;
            }
            assert!(!path.exists());
            assert!(
                connect(port, &token, target)
                    .await
                    .starts_with("HTTP/1.1 407")
            );
        })
        .await
        .unwrap();
    }
}
