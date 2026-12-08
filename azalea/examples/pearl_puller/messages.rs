//! Every line the bot says in chat, as config templates. `{name}`
//! placeholders are filled in; a template set to `""` sends nothing.

use serde::Deserialize;

use crate::{
    pull::{Outcome, Reason},
    request::{Deny, Refusal},
};

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Messages {
    /// A pearl landed in a chamber and is saved.
    pub saved: String,
    /// A pearl past `pearl_limit` wasn't saved. `{limit}`.
    pub limit_reached: String,
    /// Answer to `pull`, nobody ahead. `{left}` is one of the `pearls_*`.
    pub on_my_way: String,
    /// Answer to `pull` with others ahead. `{place}`, `{left}`.
    pub queued: String,
    pub pearls_none_left: String,
    pub pearls_one_left: String,
    /// `{count}`.
    pub pearls_left: String,
    /// Answer to `label`. `{label}`.
    pub labelled: String,
    /// `label` from someone with no chamber.
    pub no_chamber: String,
    /// Answer to `forget`. `{label}` (empty if it had none). Never coordinates.
    pub forgot: String,
    /// `pull`/`forget` named a chamber the player doesn't have.
    pub unknown_chamber: String,
    pub not_online: String,
    /// A person is attached to the bot.
    pub busy: String,
    /// `{seconds}`.
    pub pull_cooldown: String,
    pub already_queued: String,
    pub queue_full: String,
    /// A second command inside `cooldown_s`. `{seconds}`.
    pub reply_cooldown: String,
    pub pulled: String,
    /// Any failed pull. `{reason}` is one of `reasons`.
    pub failed: String,
    pub reasons: Reasons,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Reasons {
    pub owner_offline: String,
    pub unreachable: String,
    pub pearl_missing: String,
    pub disconnected: String,
    pub flipped: String,
    pub no_change: String,
    pub stuck: String,
    pub combat: String,
    pub owner_left: String,
    pub attached: String,
    pub expired: String,
    pub cancelled: String,
}

fn s(x: &str) -> String {
    x.to_owned()
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            saved: s("your pearl is saved"),
            limit_reached: s("you have {limit} pearls saved already, that one isn't"),
            on_my_way: s("on my way, {left}"),
            queued: s("queued, you're number {place}, {left}"),
            pearls_none_left: s("this was your last pearl!"),
            pearls_one_left: s("you have one more pearl"),
            pearls_left: s("you have {count} more pearls"),
            labelled: s("your newest chamber is now called {label}"),
            no_chamber: s("you don't have a chamber here"),
            forgot: s("forgot your chamber {label}"),
            unknown_chamber: s("I don't know a chamber of yours with that name"),
            not_online: s("you have to be online"),
            busy: s("busy"),
            pull_cooldown: s("wait {seconds}s before pulling again"),
            already_queued: s("you're already in the queue"),
            queue_full: s("the queue is full, try again later"),
            reply_cooldown: s("cooldown {seconds}s"),
            pulled: s("pulled your pearl, see you there"),
            failed: s("failed: {reason}"),
            reasons: Reasons::default(),
        }
    }
}

impl Default for Reasons {
    fn default() -> Self {
        Self {
            owner_offline: s("you went offline"),
            unreachable: s("couldn't reach your chamber"),
            pearl_missing: s("your pearl isn't in the chamber anymore"),
            disconnected: s("I lost the connection, try again"),
            flipped: s("flipped the trapdoor but the pearl is still there"),
            no_change: s("the trapdoor didn't respond, ask an admin"),
            stuck: s("stuck, the server didn't answer in time"),
            combat: s("had to stop because of a fight"),
            owner_left: s("you left the server"),
            attached: s("attached"),
            expired: s("you didn't join in time"),
            cancelled: s("cancelled"),
        }
    }
}

/// `template` with each `{key}` replaced by its value.
pub fn fill(template: &str, values: &[(&str, &dyn std::fmt::Display)]) -> String {
    values.iter().fold(template.to_owned(), |t, (k, v)| {
        t.replace(&format!("{{{k}}}"), &v.to_string())
    })
}

impl Messages {
    /// The end of a `pull` answer: pearls left after this one.
    pub fn left(&self, n: usize) -> String {
        match n {
            0 => self.pearls_none_left.clone(),
            1 => self.pearls_one_left.clone(),
            n => fill(&self.pearls_left, &[("count", &n)]),
        }
    }

    pub fn refusal(&self, r: &Refusal) -> String {
        match r {
            Refusal::NotOnline => self.not_online.clone(),
            Refusal::NoChamber => self.unknown_chamber.clone(),
            Refusal::Busy => self.busy.clone(),
            Refusal::Denied(Deny::Cooldown(sec)) => fill(&self.pull_cooldown, &[("seconds", sec)]),
            Refusal::Denied(Deny::AlreadyQueued) => self.already_queued.clone(),
            Refusal::Denied(Deny::QueueFull | Deny::TooManyArmed) => self.queue_full.clone(),
            // API only (holds): not worded in the config
            Refusal::Denied(d @ (Deny::TooSoon | Deny::HoldLimit)) => d.to_string(),
        }
    }

    pub fn outcome(&self, o: Outcome) -> String {
        let r = &self.reasons;
        let reason = match o {
            Outcome::Pulled => return self.pulled.clone(),
            Outcome::Failed(reason) => match reason {
                Reason::OwnerOffline => &r.owner_offline,
                Reason::Unreachable => &r.unreachable,
                Reason::PearlMissing => &r.pearl_missing,
                Reason::Disconnected => &r.disconnected,
                Reason::Flipped => &r.flipped,
                Reason::NoChange => &r.no_change,
                Reason::Stuck => &r.stuck,
                Reason::Combat => &r.combat,
                Reason::OwnerLeft => &r.owner_left,
                Reason::Attached => &r.attached,
                Reason::Expired => &r.expired,
                Reason::Cancelled => &r.cancelled,
            },
        };
        fill(&self.failed, &[("reason", reason)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults say exactly what the bot said before they were
    /// configurable (the API and webhooks keep `Outcome::message`).
    #[test]
    fn defaults_match_the_fixed_texts() {
        let m = Messages::default();
        let all = [
            Reason::OwnerOffline,
            Reason::Unreachable,
            Reason::PearlMissing,
            Reason::Disconnected,
            Reason::Flipped,
            Reason::NoChange,
            Reason::Stuck,
            Reason::Combat,
            Reason::OwnerLeft,
            Reason::Attached,
            Reason::Expired,
            Reason::Cancelled,
        ];
        for o in all
            .map(Outcome::Failed)
            .into_iter()
            .chain([Outcome::Pulled])
        {
            assert_eq!(m.outcome(o), o.message());
        }
        for r in [
            Refusal::NotOnline,
            Refusal::NoChamber,
            Refusal::Busy,
            Refusal::Denied(Deny::Cooldown(7)),
            Refusal::Denied(Deny::AlreadyQueued),
            Refusal::Denied(Deny::QueueFull),
        ] {
            assert_eq!(m.refusal(&r), r.to_string());
        }
        assert_eq!(m.left(0), "this was your last pearl!");
        assert_eq!(m.left(1), "you have one more pearl");
        assert_eq!(m.left(4), "you have 4 more pearls");
    }

    #[test]
    fn templates_fill_and_unknown_keys_stay() {
        assert_eq!(
            fill(
                "queued, #{place} {left} {x}",
                &[("place", &2), ("left", &"ok")]
            ),
            "queued, #2 ok {x}"
        );
        let m = Messages {
            failed: s("no luck ({reason})"),
            ..Messages::default()
        };
        assert_eq!(
            m.outcome(Outcome::Failed(Reason::Stuck)),
            "no luck (stuck, the server didn't answer in time)"
        );
    }
}
