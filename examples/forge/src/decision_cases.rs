use super::*;
use cadre::{CredentialGrant, auth::unified::Action as Evaluate};
mod prior {
    use super::*;
    use cadre::auth::{Read, Write, unified::Action};
    impl AccessRecord {
        fn belongs(&self, user: &Account, member: Option<&Membership>) -> bool {
            member.is_some_and(|m| m.org == self.project.org && m.user == user.id)
                && self.seat.user == user.id
                && self.seat.project == self.project.id
        }
    }

    #[derive(Clone, Copy, Default)]
    pub struct Browse;
    impl Action for Browse {
        type Backend = Backend;
        type Target = AccessRecord;
        type Kind = Read;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, r): (Option<&Membership>, &AccessRecord),
        ) -> Decision {
            if !r.belongs(user, m) {
                return Decision::Hide;
            }
            if matches!(grant, CredentialGrant::Bearer(g) if g.project != r.project.id) {
                return Decision::Deny;
            }
            Decision::Allow
        }
    }

    // Keep each write proof specific to its operation. Only draft creation
    // accepts a scoped bearer grant, and only managers delegate publication.
    fn decide_write(
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
        allowed: bool,
        accepts_draft_key: bool,
    ) -> Decision {
        if !r.belongs(user, m) {
            return Decision::Hide;
        }
        if let CredentialGrant::Bearer(g) = grant
            && (!accepts_draft_key || !g.write || g.project != r.project.id)
        {
            return Decision::Deny;
        }
        if allowed {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }

    #[derive(Clone, Copy, Default)]
    pub struct CreateDraft;
    impl Action for CreateDraft {
        type Backend = Backend;
        type Target = AccessRecord;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, r): (Option<&Membership>, &AccessRecord),
        ) -> Decision {
            decide_write(user, m, grant, r, r.seat.role == "author", true)
        }
    }
    #[derive(Clone, Copy, Default)]
    pub struct EditDraft;
    impl Action for EditDraft {
        type Backend = Backend;
        type Target = DraftTarget;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, target): (Option<&Membership>, &DraftTarget),
        ) -> Decision {
            let a = &target.access;
            let r = &target.release;
            decide_write(
                user,
                m,
                grant,
                a,
                a.seat.role == "author" && r.author == user.id && r.project == a.project.id,
                false,
            )
        }
    }

    #[derive(Clone, Copy)]
    pub struct CastReview(pub i64);
    impl Action for CastReview {
        type Backend = Backend;
        type Target = AccessRecord;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, r): (Option<&Membership>, &AccessRecord),
        ) -> Decision {
            decide_write(
                user,
                m,
                grant,
                r,
                r.seat.role == "reviewer" && self.0 != user.id,
                false,
            )
        }
    }

    #[derive(Clone, Copy)]
    pub struct Administer;
    impl Action for Administer {
        type Backend = Backend;
        type Target = AccessRecord;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, r): (Option<&Membership>, &AccessRecord),
        ) -> Decision {
            decide_write(user, m, grant, r, r.seat.role == "admin", false)
        }
    }

    #[derive(Clone, Copy)]
    pub struct ManageRelease;
    impl Action for ManageRelease {
        type Backend = Backend;
        type Target = AccessRecord;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, ScopeGrant>,
            (m, r): (Option<&Membership>, &AccessRecord),
        ) -> Decision {
            decide_write(user, m, grant, r, r.seat.role == "manager", false)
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
            "DECISIONS forge {} allow={} deny={} hide={}",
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
    let keys = [
        None,
        Some(ScopeGrant {
            project: ProjectId::new(10).unwrap(),
            write: false,
        }),
        Some(ScopeGrant {
            project: ProjectId::new(10).unwrap(),
            write: true,
        }),
        Some(ScopeGrant {
            project: ProjectId::new(11).unwrap(),
            write: true,
        }),
    ];
    let mut counts = Counts::default();
    let mut jobs = 0;
    for key in &keys {
        let grant = || {
            key.as_ref()
                .map_or(CredentialGrant::Session, CredentialGrant::Bearer)
        };
        for m in [
            None,
            Some(Membership {
                id: 1,
                org: OrgId::new(4).unwrap(),
                user: 1,
            }),
            Some(Membership {
                id: 1,
                org: OrgId::new(5).unwrap(),
                user: 1,
            }),
            Some(Membership {
                id: 1,
                org: OrgId::new(4).unwrap(),
                user: 2,
            }),
        ] {
            for role in ["reviewer", "author", "admin", "manager", "other"] {
                for (project, account) in [(10, 1), (11, 1), (10, 2)] {
                    let access = AccessRecord {
                        project: Project {
                            id: ProjectId::new(10).unwrap(),
                            org: OrgId::new(4).unwrap(),
                            name: String::new(),
                            description: String::new(),
                            public: false,
                            connected: false,
                            simulate_failure: false,
                        },
                        seat: Assignment {
                            id: 1,
                            generation: 1,
                            role: role.to_owned(),
                            project: ProjectId::new(project).unwrap(),
                            user: account,
                        },
                    };
                    if let Some(scope) = &key
                        && m.as_ref().is_some_and(|m| m.org.get() == 4 && m.user == 1)
                    {
                        assert_eq!(
                            Evaluate::decide(BearerProbe, &user, grant(), (m.as_ref(), &access)),
                            Decision::Allow
                        );
                        assert_eq!(
                            cadre::DelegatedAction::decide_delegated(
                                BearerProbe,
                                &user,
                                m.as_ref(),
                                Some(scope),
                                &access
                            ),
                            Decision::Deny
                        );
                    }
                    if role == "manager"
                        && project == 10
                        && account == 1
                        && key.is_none()
                        && m.as_ref().is_some_and(|m| m.org.get() == 4 && m.user == 1)
                    {
                        assert_eq!(
                            Evaluate::decide(SessionProbe, &user, grant(), (m.as_ref(), &access)),
                            Decision::Allow
                        );
                        assert_eq!(
                            cadre::DelegatedAction::decide_delegated(
                                SessionProbe,
                                &user,
                                m.as_ref(),
                                None,
                                &access
                            ),
                            Decision::Deny
                        );
                        println!("ORIGIN session allowed, managed worker denied");
                    }
                    jobs += 1;
                    assert_eq!(
                        Evaluate::decide(
                            prior::ManageRelease,
                            &user,
                            grant(),
                            (m.as_ref(), &access)
                        ),
                        cadre::DelegatedAction::decide_delegated(
                            ManageRelease,
                            &user,
                            m.as_ref(),
                            key.as_ref(),
                            &access
                        )
                    );
                    compare!(
                        counts,
                        user,
                        grant(),
                        (m.as_ref(), &access),
                        Browse,
                        CreateDraft,
                        Administer,
                        ManageRelease
                    );
                    for (project, author) in [(10, 1), (10, 2), (11, 1)] {
                        let d = DraftTarget {
                            access: AccessRecord {
                                project: access.project.clone(),
                                seat: access.seat.clone(),
                            },
                            release: Release {
                                id: ReleaseId::new(1).unwrap(),
                                project: ProjectId::new(project).unwrap(),
                                author,
                                revision: 1,
                                status: "draft".into(),
                            },
                        };
                        compare!(counts, user, grant(), (m.as_ref(), &d), EditDraft);
                        let actual = Evaluate::decide(CastReview, &user, grant(), (m.as_ref(), &d));
                        if project == access.project.id.get() {
                            counts.compare(
                                Evaluate::decide(
                                    prior::CastReview(author),
                                    &user,
                                    grant(),
                                    (m.as_ref(), &access),
                                ),
                                actual,
                                "CastReview",
                            );
                        } else {
                            assert_ne!(actual, Decision::Allow);
                        }
                    }
                }
            }
        }
    }
    assert_eq!(jobs, 240);
    println!("WORKER forge {jobs}");
    counts.finish();
}

#[derive(Clone, Copy)]
struct SessionProbe;
impl super::Action for SessionProbe {
    type On = Write<AccessRecord, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.is_session())
    }
}

#[derive(Clone, Copy)]
struct BearerProbe;
impl super::Action for BearerProbe {
    type On = Write<AccessRecord, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.is_bearer())
    }
}
