use super::*;
use cadre::{CredentialGrant, auth::unified::Action as Evaluate};
mod prior {
    use super::*;
    use cadre::{
        auth::unified::{Action, TenantScope},
        auth::{Read, Write},
    };
    #[derive(Clone, Copy)]
    pub struct Browse;
    impl Action for Browse {
        type Target = TenantScope;
        type Backend = Backend;
        type Kind = Read;
        fn decide(self, u: &Account, g: CredentialGrant<'_, Scopes>, m: &Member) -> Decision {
            if u.id == m.account && !matches!(g,CredentialGrant::Bearer(s) if !s.list) {
                Decision::Allow
            } else {
                Decision::Deny
            }
        }
    }
    #[derive(Clone, Copy, Default)]
    pub struct DeclareIncident;
    impl Action for DeclareIncident {
        type Target = TenantScope;
        type Backend = Backend;
        type Kind = Write;
        fn decide(self, u: &Account, g: CredentialGrant<'_, Scopes>, m: &Member) -> Decision {
            if u.id == m.account && !matches!(g,CredentialGrant::Bearer(s) if !s.declare) {
                Decision::Allow
            } else {
                Decision::Deny
            }
        }
    }
    #[derive(Clone, Copy, Default)]
    pub struct ManageSettings;
    impl Action for ManageSettings {
        type Target = TenantScope;
        type Backend = Backend;
        type Kind = Write;
        fn decide(self, u: &Account, g: CredentialGrant<'_, Scopes>, m: &Member) -> Decision {
            if u.id == m.account && m.manager && matches!(g, CredentialGrant::Session) {
                Decision::Allow
            } else {
                Decision::Deny
            }
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Respond {
        Acknowledge,
        Coordinate,
        Command,
    }
    impl Action for Respond {
        type Backend = Backend;
        type Target = Incident;
        type Kind = Write;
        fn decide(
            self,
            u: &Account,
            g: CredentialGrant<'_, Scopes>,
            (m, i): (Option<&Member>, &Incident),
        ) -> Decision {
            let Some(m) = m.filter(|m| m.workspace == i.workspace && m.account == u.id) else {
                return Decision::Hide;
            };
            let ok = match self {
                Self::Acknowledge => !matches!(g,CredentialGrant::Bearer(s) if !s.acknowledge),
                Self::Coordinate => matches!(g, CredentialGrant::Session),
                Self::Command => {
                    matches!(g, CredentialGrant::Session)
                        && (m.manager || i.commander == Some(u.id))
                }
            };
            if ok { Decision::Allow } else { Decision::Deny }
        }
    }
}

#[derive(Default)]
struct Counts {
    allow: usize,
    deny: usize,
    hide: usize,
}
impl Counts {
    fn compare(&mut self, old: Decision, new: Decision, action: &str) {
        assert_eq!(old, new, "{action}");
        match new {
            Decision::Allow => self.allow += 1,
            Decision::Deny => self.deny += 1,
            Decision::Hide => self.hide += 1,
        }
    }
    fn finish(self) {
        assert!(self.allow > 0 && self.deny > 0 && self.hide > 0);
        println!(
            "DECISIONS beacon {} allow={} deny={} hide={}",
            self.allow + self.deny + self.hide,
            self.allow,
            self.deny,
            self.hide
        )
    }
}
macro_rules! compare {
    ($counts:expr,$user:expr,$grant:expr,$subject:expr,$($act:ident $(($arg:expr))?),+) => {$(
        $counts.compare(Evaluate::decide(prior::$act $(($arg))?, &$user,$grant,$subject),Evaluate::decide($act $(($arg))?, &$user,$grant,$subject),stringify!($act));
    )+};
}
#[test]
fn same_decisions() {
    let user = Account {
        id: 1,
        name: String::new(),
        email: String::new(),
        password_hash: String::new(),
    };
    let mut counts = Counts::default();
    for flags in 0..=8 {
        let scopes = Scopes {
            list: flags & 1 != 0,
            declare: flags & 2 != 0,
            acknowledge: flags & 4 != 0,
        };
        let grant = || {
            if flags == 8 {
                CredentialGrant::Session
            } else {
                CredentialGrant::Bearer(&scopes)
            }
        };
        for m in [
            None,
            Some((4, 1, true)),
            Some((4, 1, false)),
            Some((4, 2, true)),
            Some((5, 1, true)),
        ] {
            let member = m.map(|(workspace, account, manager)| Member {
                id: 1,
                workspace,
                account,
                manager,
            });
            if let Some(m) = &member {
                compare!(
                    counts,
                    user,
                    grant(),
                    m,
                    Browse,
                    DeclareIncident,
                    ManageSettings
                );
            }
            for commander in [None, Some(1), Some(2)] {
                let i = Incident {
                    id: 1,
                    workspace: 4,
                    service: 1,
                    component: 1,
                    team: 1,
                    fingerprint: String::new(),
                    title: String::new(),
                    phase: String::new(),
                    severity: 1,
                    commander,
                    opened: jiff::Timestamp::UNIX_EPOCH,
                    due: jiff::Timestamp::UNIX_EPOCH,
                    resolved: None,
                    revision: 1,
                };
                macro_rules! event {
                    ($v:ident, $event:expr) => {
                        counts.compare(
                            Evaluate::decide(
                                prior::Respond::$v,
                                &user,
                                grant(),
                                (member.as_ref(), &i),
                            ),
                            Evaluate::decide($event, &user, grant(), (member.as_ref(), &i)),
                            stringify!($v),
                        )
                    };
                }
                event!(Acknowledge, Internal::Acknowledge);
                event!(Coordinate, Internal::Assign);
                event!(Coordinate, Internal::Identify);
                event!(Coordinate, Internal::Monitor);
                event!(Coordinate, Internal::Note);
                event!(Command, Internal::Preview);
                event!(Command, CustomerUpdate::Publish);
                event!(Command, CustomerUpdate::Resolve);
                event!(Command, Internal::Severity);
            }
        }
    }
    counts.finish();
}

#[test]
fn wire_events() {
    use crate::incidents::Event;
    let parse = |key| serde_json::from_value::<Event>(serde_json::Value::String(String::from(key)));
    assert!(matches!(
        parse("publish"),
        Ok(Event::Customer(CustomerUpdate::Publish))
    ));
    assert!(matches!(
        parse("resolve"),
        Ok(Event::Customer(CustomerUpdate::Resolve))
    ));
    assert!(matches!(
        parse("preview"),
        Ok(Event::Internal(Internal::Preview))
    ));
    assert!(matches!(
        parse("severity"),
        Ok(Event::Internal(Internal::Severity))
    ));
    assert!(matches!(
        parse("assign"),
        Ok(Event::Internal(Internal::Assign))
    ));
    assert!(matches!(parse("note"), Ok(Event::Internal(Internal::Note))));
    assert!(matches!(
        parse("monitor"),
        Ok(Event::Internal(Internal::Monitor))
    ));
    assert!(matches!(
        parse("identify"),
        Ok(Event::Internal(Internal::Identify))
    ));
    assert!(matches!(
        parse("acknowledge"),
        Ok(Event::Internal(Internal::Acknowledge))
    ));
    assert!(parse("unknown").is_err());
}
