//! Operator confirmation in the chat (ADR 0083).
//!
//! An operator-authority command needs the operator, who is normally at a
//! terminal. Where the command has none, it refuses with an approval
//! request: an identifier, and a paragraph saying exactly what an approval
//! would authorize. The user answers in the chat, and the answer reaches
//! Haydn through a channel the model does not write: the host's report of
//! the user's answer to a question, or of the user's own message. The
//! command then runs again and finds the approval.
//!
//! An approval is bound to a digest of the action (its words, the run,
//! the checkout and its tree, every value shown), is used once, and ends
//! 30 minutes after the answer or when the tree changes, whichever comes first.
//!
//! What a model says never counts: only [`answer`], called for a hook
//! event that reports the user's reply, moves a request out of `Pending`.

use std::cell::RefCell;

use sha2::{Digest, Sha256};

use super::hook::HookVerdict;
use super::ports::{Choice, Clock, Operator, RunStore};
use crate::Result;

/// How long an answer, or an unanswered request, stays usable.
pub const LIFETIME_MS: u64 = 30 * 60 * 1000;
/// Closed approvals are kept this long for the report, then forgotten.
const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatState {
    /// Asked; the user has not answered.
    Pending,
    /// The user approved; no command has used it.
    Approved,
    /// The user refused; no command has reported it.
    Refused,
    /// A command ran on this approval.
    Used,
    /// A command reported the refusal.
    Closed,
}

impl ChatState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Refused => "refused",
            Self::Used => "used",
            Self::Closed => "closed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "approved" => Self::Approved,
            "refused" => Self::Refused,
            "used" => Self::Used,
            "closed" => Self::Closed,
            _ => return None,
        })
    }
}

/// One approval request, as the store keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatApproval {
    pub id: String,
    /// Binds the approval to one action; see [`Action::digest`].
    pub digest: String,
    /// The confirmation word the terminal would have asked for.
    pub word: String,
    /// What an approval authorizes, in one paragraph.
    pub summary: String,
    pub checkout: String,
    pub tree: String,
    pub run_id: Option<String>,
    pub requested_ms: u64,
    pub state: ChatState,
    pub decided_ms: Option<u64>,
    pub used_ms: Option<u64>,
    /// Where the answer came from: `question` or `message`.
    pub channel: Option<String>,
}

impl ChatApproval {
    /// Whether the request, or the answer to it, has not yet expired.
    pub(super) fn live(&self, now: u64) -> bool {
        let since = match self.state {
            ChatState::Pending => self.requested_ms,
            _ => self.decided_ms.unwrap_or(self.requested_ms),
        };
        now < since.saturating_add(LIFETIME_MS)
    }

    /// The action in one line, for a report.
    pub fn headline(&self) -> &str {
        self.summary.split(". ").next().unwrap_or(&self.summary)
    }
}

/// What a command asks the operator to confirm.
pub struct Action<'a> {
    pub word: &'a str,
    pub presentation: &'a str,
    pub checkout: &'a str,
    pub tree: &'a str,
}

impl Action<'_> {
    /// A digest over every field, each prefixed with its length, so no
    /// two actions share one by moving text between fields.
    pub fn digest(&self) -> String {
        self.digest_bound(None)
    }

    fn digest_bound(&self, binding: Option<&str>) -> String {
        let mut hasher = Sha256::new();
        for field in [self.word, self.presentation, self.checkout, self.tree]
            .into_iter()
            .chain(binding)
        {
            hasher.update(field.len().to_le_bytes());
            hasher.update(field.as_bytes());
        }
        hex(&hasher.finalize())
    }

    /// One paragraph naming what an approval authorizes.
    pub fn summary(&self) -> String {
        let mut text = squeeze(self.presentation);
        // The digest binds the whole tree; the user reads a prefix.
        let tree = self.tree.get(..12).unwrap_or(self.tree);
        for (label, value) in [("Checkout", self.checkout), ("Tree", tree)] {
            if !value.is_empty() {
                text.push_str(&format!(" {label}: {value}."));
            }
        }
        text
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A new request's identifier: the digest and the time, so a repeated
/// request after an answer has a new one, which an older answer cannot match.
fn request_id(digest: &str, requested_ms: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(digest.as_bytes());
    hasher.update(requested_ms.to_le_bytes());
    format!("ap-{}", &hex(&hasher.finalize())[..8])
}

/// Whitespace runs as single spaces, so a quoted paragraph compares
/// equal however the host wraps it.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `text` holds `id` as a whole word.
fn mentions(text: &str, id: &str) -> bool {
    let text = text.to_lowercase();
    let word = |c: char| c.is_alphanumeric() || c == '-';
    text.match_indices(id).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(word)
            && !text[at + id.len()..].chars().next().is_some_and(word)
    })
}

/// What one answer chose among the requests its question named: the
/// requests approved, those refused by name, and whether it refused all.
#[derive(Default)]
struct Selection {
    approved: Vec<String>,
    denied: Vec<String>,
    reject_all: bool,
}

/// The label of the option that refuses every reply of a group.
pub const REJECT_ALL: &str = "Reject all";

/// The option label that approves one request: `Approve ID`, or
/// `Approve ID for LABEL` when a group names what the request is about.
/// A label holds no comma, which is how a host joins several choices.
pub fn approve_label(id: &str, label: &str) -> String {
    let label: String = label
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if label.is_empty() {
        format!("Approve {id}")
    } else {
        format!("Approve {id} for {label}")
    }
}

const START_REVIEW: &str = "Start review";
const KEEP_REVIEW_PENDING: &str = "Keep review pending";

/// What `answer` chose among the `asked` requests, or `None` when any part
/// of it is not exactly one of the offered options: `Approve ID`,
/// `Approve ID for LABEL`, `Deny ID` or `Reject all`, several joined by a
/// comma the way a host reports a multiple choice.
fn select(answer: &str, asked: &[&ChatApproval]) -> Option<Selection> {
    let mut chosen = Selection::default();
    for part in answer.split(',') {
        let part = squeeze(part).to_lowercase();
        let part = part.trim_matches(|c: char| matches!(c, '.' | '!' | '"' | '\'' | '`' | ' '));
        if part == REJECT_ALL.to_lowercase() {
            chosen.reject_all = true;
            continue;
        }
        if let [request] = asked
            && request.word == "review"
        {
            if part == START_REVIEW.to_lowercase() {
                chosen.approved.push(request.id.clone());
                continue;
            }
            if part == KEEP_REVIEW_PENDING.to_lowercase() {
                chosen.denied.push(request.id.clone());
                continue;
            }
        }
        let named = asked.iter().find_map(|request| {
            for (word, approves) in [("approve", true), ("deny", false)] {
                let Some(rest) = part.strip_prefix(&format!("{word} {}", request.id)) else {
                    continue;
                };
                // `for LABEL` names what the option is about: one word.
                let label_only = rest
                    .strip_prefix(" for ")
                    .is_some_and(|label| !label.is_empty() && !label.contains(' '));
                if rest.is_empty() || label_only {
                    return Some((request.id.clone(), approves));
                }
            }
            None
        });
        match named {
            Some((id, true)) => chosen.approved.push(id),
            Some((id, false)) => chosen.denied.push(id),
            None => return None,
        }
    }
    let contradicts = chosen.approved.iter().any(|id| chosen.denied.contains(id))
        || (chosen.reject_all && !chosen.approved.is_empty());
    (!contradicts).then_some(chosen)
}

/// The user's reply, as a host reports it.
pub enum Reply {
    /// The answers to questions the agent asked: each question's text and
    /// the answer chosen or typed.
    Questions(Vec<(String, String)>),
    /// A message the user sent.
    Message(String),
}

impl Reply {
    fn channel(&self) -> &'static str {
        match self {
            Self::Questions(_) => "question",
            Self::Message(_) => "message",
        }
    }
}

/// What a reply decided, and what it failed to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Judgement {
    /// Request identifiers with `true` for an approval.
    pub decided: Vec<(String, bool)>,
    /// Why a reply that names a request did not decide it.
    pub notes: Vec<String>,
}

/// Which pending requests `reply` approves or refuses. A question counts
/// only when it quotes each request's identifier and its summary in full,
/// so the user saw what they were authorizing.
///
/// One question can put several requests at once, as a multiple choice with
/// an option for each. The requests the answer selects are approved; the
/// others the question named are refused, because the user saw them and
/// left them out.
pub fn judge(reply: &Reply, pending: &[ChatApproval], now: u64) -> Judgement {
    let mut judged = Judgement::default();
    let pending: Vec<&ChatApproval> = pending
        .iter()
        .filter(|request| request.state == ChatState::Pending)
        .collect();
    match reply {
        Reply::Questions(answers) => {
            for (question, answer) in answers {
                let asked: Vec<&ChatApproval> = pending
                    .iter()
                    .copied()
                    .filter(|request| mentions(question, &request.id))
                    .collect();
                let mut eligible = Vec::new();
                for request in &asked {
                    let id = &request.id;
                    if !request.live(now) {
                        judged.notes.push(format!(
                            "request {id} expired; run the command again for a new one."
                        ));
                    } else if !squeeze(question).contains(&squeeze(&request.summary)) {
                        judged.notes.push(format!(
                            "the question about {id} does not quote its summary in full, so the answer was not recorded. Ask again with the summary verbatim."
                        ));
                    } else {
                        eligible.push(*request);
                    }
                }
                if eligible.is_empty() {
                    continue;
                }
                let Some(chosen) = select(answer, &asked) else {
                    for request in eligible {
                        let id = &request.id;
                        judged.notes.push(format!(
                            "the answer about {id} was not one of the offered options (`Approve {id}`, `Deny {id}` or `{REJECT_ALL}`), so nothing was recorded."
                        ));
                    }
                    continue;
                };
                for request in eligible {
                    let approved = chosen.approved.contains(&request.id);
                    judged.decided.push((request.id.clone(), approved));
                }
            }
        }
        Reply::Message(text) => {
            for request in pending.iter().filter(|request| mentions(text, &request.id)) {
                let id = &request.id;
                if !request.live(now) {
                    judged.notes.push(format!(
                        "request {id} expired; run the command again for a new one."
                    ));
                } else if let Some(approved) = message_verdict(text, id) {
                    judged.decided.push((id.clone(), approved));
                } else {
                    judged.notes.push(format!(
                        "the user's message names {id} but is not exactly `approve {id}` or `deny {id}`, so nothing was recorded."
                    ));
                }
            }
        }
    }
    judged
}

/// `Some(true)` for exactly `approve ID` and `Some(false)` for `deny ID`,
/// ignoring case, spacing and quoting around it.
fn message_verdict(text: &str, id: &str) -> Option<bool> {
    let text = squeeze(text).to_lowercase();
    let text = text.trim_matches(|c: char| matches!(c, '.' | '!' | '"' | '\'' | '`' | ' '));
    if text == format!("approve {id}") {
        Some(true)
    } else if text == format!("deny {id}") {
        Some(false)
    } else {
        None
    }
}

/// Record what the user's reply decided, and say it to the agent. Only a
/// reply that decides a pending request, or fails to, is said; any other
/// stays silent and touches nothing.
pub fn answer(store: &dyn RunStore, clock: &dyn Clock, reply: &Reply) -> Result<HookVerdict> {
    if !store.exists() {
        return Ok(HookVerdict::Allow);
    }
    let now = clock.now_ms();
    let pending: Vec<_> = store
        .read()?
        .chat_approvals()?
        .into_iter()
        .filter(|request| request.state == ChatState::Pending)
        .collect();
    if pending.is_empty() {
        return Ok(HookVerdict::Allow);
    }
    let judged = judge(reply, &pending, now);
    let mut said = judged.notes;
    if !judged.decided.is_empty() {
        let tx = store.begin()?;
        for (id, approved) in &judged.decided {
            let Some(mut request) = pending.iter().find(|request| &request.id == id).cloned()
            else {
                continue;
            };
            request.state = if *approved {
                ChatState::Approved
            } else {
                ChatState::Refused
            };
            request.decided_ms = Some(now);
            request.channel = Some(reply.channel().to_owned());
            tx.save_chat_approval(&request)?;
            said.push(if *approved {
                format!(
                    "Haydn recorded the user's approval {id}. Run the same command again now: it is valid once, for 30 minutes, while the tree is unchanged."
                )
            } else {
                format!(
                    "Haydn recorded the user's refusal of {id}. Do not run that command again unless the user asks."
                )
            });
        }
        tx.commit()?;
    }
    Ok(if said.is_empty() {
        HookVerdict::Allow
    } else {
        HookVerdict::Advise(said.join("\n"))
    })
}

/// What the agent is told when a command needs an approval.
fn request_text(request: &ChatApproval) -> String {
    let id = &request.id;
    let (yes, no) = if request.word == "review" {
        (START_REVIEW.to_owned(), KEEP_REVIEW_PENDING.to_owned())
    } else {
        (format!("Approve {id}"), format!("Deny {id}"))
    };
    format!(
        "Haydn needs the user's approval before this runs. Request {id}, valid 30 minutes while the tree is unchanged.\n\
         What it authorizes: {summary}\n\
         Ask the user in the chat, with your host's question tool if it has one. Quote the request id and the text after \"What it authorizes:\" verbatim in the question, and offer exactly two options, `{yes}` and `{no}`. Haydn takes the approval from the user's own answer or message; anything you or a command write, including a quote of the id, does not count. Without a question tool, ask in your reply; the user answers with a message that is exactly `approve {id}` or `deny {id}`. After the user approves, run this same command again.",
        summary = request.summary,
    )
}

/// What the agent is told when a command needs the user's verdict on each
/// of several requests: one multiple choice, an option for each.
fn group_request_text(asking: &[(&str, &ChatApproval)]) -> String {
    let mut text = format!(
        "Haydn needs the user's approval of each of these {} items before any is acted on, valid 30 minutes while the tree is unchanged. The user decides on each one.\n",
        asking.len()
    );
    for (label, request) in asking {
        text.push_str(&format!(
            "- Request {id}, option `{option}`\n  What it authorizes: {summary}\n",
            id = request.id,
            option = approve_label(&request.id, label),
            summary = request.summary,
        ));
    }
    text.push_str(&format!(
        "Ask the user in the chat with your host's question tool, as one multiple choice that lets them select several options. Quote every request id and each text after \"What it authorizes:\" verbatim in the question. Offer one option for each item, labelled exactly as given above, with the item's full text as the option's description, and the option `{REJECT_ALL}`. If the tool limits the options per question, split the items over several questions of at most three items each, each with its own `{REJECT_ALL}`. The user selects the items to approve; Haydn rejects every item of a question that they leave out, and a rejected item stays a draft the user can have edited and drafted again. Haydn takes the verdicts only from the user's own answer; anything you or a command write, including a quote of an id, does not count. Without a question tool, ask in your reply; the user answers each item with a message that is exactly `approve ID` or `deny ID`. After the user answers, run this same command again."
    ));
    text
}

/// The operator for a command run without a terminal: it finds the
/// user's approval of exactly this action, or asks for one.
///
/// It reads a snapshot taken before the command and leaves what it
/// decided in [`ChatOperator::changes`], for the caller to store after the
/// command, because a command holds the store's writer while it asks.
pub struct ChatOperator {
    checkout: String,
    tree: String,
    run_id: Option<String>,
    now: u64,
    known: Vec<ChatApproval>,
    changes: RefCell<Vec<ChatApproval>>,
}

impl ChatOperator {
    /// `known` is the store's approvals; `checkout` and `tree` name where
    /// the command runs, and `run_id` the run it is about.
    pub fn new(
        known: Vec<ChatApproval>,
        checkout: String,
        tree: String,
        run_id: Option<String>,
        clock: &dyn Clock,
    ) -> Self {
        Self {
            checkout,
            tree,
            run_id,
            now: clock.now_ms(),
            known,
            changes: RefCell::default(),
        }
    }

    /// Requests made and approvals spent, to store.
    pub fn changes(&self) -> Vec<ChatApproval> {
        self.changes.borrow().clone()
    }
    fn confirm_action(
        &self,
        presentation: &str,
        word: &str,
        binding: Option<&str>,
    ) -> Result<bool> {
        let action = Action {
            word,
            presentation,
            checkout: &self.checkout,
            tree: &self.tree,
        };
        let digest = action.digest_bound(binding);
        let now = self.now;
        let found = self
            .known
            .iter()
            .filter(|request| request.digest == digest && request.live(now))
            .filter(|request| {
                matches!(
                    request.state,
                    ChatState::Pending | ChatState::Approved | ChatState::Refused
                )
            })
            .max_by_key(|request| request.requested_ms);
        let mut changes = self.changes.borrow_mut();
        if let Some(request) = changes
            .iter()
            .find(|request| request.digest == digest && request.state == ChatState::Pending)
        {
            return Err(request_text(request).into());
        }
        match found {
            Some(request) if request.state == ChatState::Approved => {
                let mut spent = request.clone();
                spent.state = ChatState::Used;
                spent.used_ms = Some(now);
                changes.push(spent);
                Ok(true)
            }
            Some(request) if request.state == ChatState::Refused => {
                let mut closed = request.clone();
                closed.state = ChatState::Closed;
                changes.push(closed);
                Ok(false)
            }
            Some(request) => Err(request_text(request).into()),
            None => {
                let request = ChatApproval {
                    id: request_id(&digest, now),
                    digest,
                    word: word.to_owned(),
                    summary: if binding.is_some() {
                        squeeze(presentation)
                    } else {
                        action.summary()
                    },
                    checkout: self.checkout.clone(),
                    tree: self.tree.clone(),
                    run_id: self.run_id.clone(),
                    requested_ms: now,
                    state: ChatState::Pending,
                    decided_ms: None,
                    used_ms: None,
                    channel: None,
                };
                let text = request_text(&request);
                changes.push(request);
                Err(text.into())
            }
        }
    }
}

impl Operator for ChatOperator {
    /// Always available: `confirm` finds the approval or asks for it.
    fn require_available(&self) -> Result<()> {
        Ok(())
    }

    fn confirm(&self, presentation: &str, word: &str) -> Result<bool> {
        self.confirm_action(presentation, word, None)
    }

    fn confirm_bound(&self, presentation: &str, word: &str, binding: &str) -> Result<bool> {
        self.confirm_action(presentation, word, Some(binding))
    }

    /// One request for each item, each bound to that item's own text, so
    /// the user approves or refuses them separately. Nothing is spent until
    /// every item has a verdict: an approval used by a command that then
    /// asks about another item would be lost.
    fn choose(&self, _heading: &str, items: &[Choice]) -> Result<Vec<Option<bool>>> {
        let now = self.now;
        let mut changes = self.changes.borrow_mut();
        let mut settled: Vec<Option<ChatApproval>> = Vec::new();
        let mut asking: Vec<(&str, ChatApproval)> = Vec::new();
        for item in items {
            let action = Action {
                word: "approve",
                presentation: &item.text,
                checkout: &self.checkout,
                tree: &self.tree,
            };
            let digest = action.digest();
            let asked_now = changes
                .iter()
                .find(|request| request.digest == digest && request.state == ChatState::Pending)
                .cloned();
            let known = self
                .known
                .iter()
                .filter(|request| request.digest == digest && request.live(now))
                .filter(|request| {
                    matches!(
                        request.state,
                        ChatState::Pending | ChatState::Approved | ChatState::Refused
                    )
                })
                .max_by_key(|request| request.requested_ms)
                .cloned();
            match asked_now.or(known) {
                Some(request) if request.state == ChatState::Pending => {
                    settled.push(None);
                    asking.push((&item.label, request));
                }
                Some(request) => settled.push(Some(request)),
                None => {
                    let request = ChatApproval {
                        id: request_id(&digest, now),
                        digest,
                        word: "approve".to_owned(),
                        summary: action.summary(),
                        checkout: self.checkout.clone(),
                        tree: self.tree.clone(),
                        run_id: self.run_id.clone(),
                        requested_ms: now,
                        state: ChatState::Pending,
                        decided_ms: None,
                        used_ms: None,
                        channel: None,
                    };
                    changes.push(request.clone());
                    settled.push(None);
                    asking.push((&item.label, request));
                }
            }
        }
        if !asking.is_empty() {
            let asking: Vec<(&str, &ChatApproval)> = asking
                .iter()
                .map(|(label, request)| (*label, request))
                .collect();
            return Err(group_request_text(&asking).into());
        }
        let mut verdicts = Vec::new();
        for request in settled.into_iter().flatten() {
            let mut next = request.clone();
            let approved = request.state == ChatState::Approved;
            if approved {
                next.state = ChatState::Used;
                next.used_ms = Some(now);
            } else {
                next.state = ChatState::Closed;
            }
            changes.push(next);
            verdicts.push(Some(approved));
        }
        Ok(verdicts)
    }
}

/// Whether the user refused this action in `checkout`, on any tree, and a
/// command already reported the refusal, within the store's retention. A
/// command that asks by itself, such as `check` importing a repository's
/// policy files, uses it so that a refusal of the same words is not asked
/// again at every run; changed words are a new question. A refusal not yet
/// reported is left to [`ChatOperator::confirm`], which reports it once.
pub fn refused(known: &[ChatApproval], checkout: &str, word: &str, presentation: &str) -> bool {
    known.iter().any(|request| {
        request.state == ChatState::Closed
            && request.checkout == checkout
            && request.word == word
            && Action {
                word,
                presentation,
                checkout,
                tree: &request.tree,
            }
            .digest()
                == request.digest
    })
}

/// Store what a [`ChatOperator`] decided, and forget old closed requests.
pub fn settle(store: &dyn RunStore, clock: &dyn Clock, changes: &[ChatApproval]) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let tx = store.begin()?;
    for request in changes {
        tx.save_chat_approval(request)?;
    }
    tx.prune_chat_approvals(clock.now_ms().saturating_sub(RETENTION_MS))?;
    tx.commit()
}

/// The approvals a run used, for its report.
pub fn used_for(records: &dyn super::ports::Records, run_id: &str) -> Result<Vec<ChatApproval>> {
    Ok(records
        .chat_approvals()?
        .into_iter()
        .filter(|request| {
            request.state == ChatState::Used && request.run_id.as_deref() == Some(run_id)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(u64);
    impl Clock for Fixed {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn operator(known: Vec<ChatApproval>, now: u64) -> ChatOperator {
        ChatOperator::new(
            known,
            "/r".into(),
            "tree1".into(),
            Some("run1".into()),
            &Fixed(now),
        )
    }

    fn id_of(error: &dyn std::error::Error) -> String {
        let text = error.to_string();
        let at = text.find("Request ap-").unwrap() + "Request ".len();
        text[at..at + 11].to_owned()
    }

    fn asked(presentation: &str, now: u64) -> ChatApproval {
        let operator = operator(Vec::new(), now);
        assert!(operator.confirm(presentation, "revise").is_err());
        operator.changes().remove(0)
    }

    fn approved(mut request: ChatApproval, at: u64) -> ChatApproval {
        request.state = ChatState::Approved;
        request.decided_ms = Some(at);
        request
    }

    #[test]
    fn without_an_approval_the_command_is_refused_with_a_request() {
        let operator = operator(Vec::new(), 1_000);
        let error = operator
            .confirm("Revise the policy.\nRun: r", "revise")
            .unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("What it authorizes: Revise the policy. Run: r"),
            "{text}"
        );
        assert!(
            text.contains("Approve ap-") && text.contains("Deny ap-"),
            "{text}"
        );
        let changes = operator.changes();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].state, ChatState::Pending);
        assert_eq!(id_of(error.as_ref()), changes[0].id);
        assert_eq!(changes[0].run_id.as_deref(), Some("run1"));
    }

    #[test]
    fn asking_twice_in_one_command_asks_once() {
        let operator = operator(Vec::new(), 1_000);
        let first = operator.confirm("Do it.", "go").unwrap_err().to_string();
        let second = operator.confirm("Do it.", "go").unwrap_err().to_string();
        assert_eq!(first, second);
        assert_eq!(operator.changes().len(), 1);
    }

    #[test]
    fn a_pending_request_is_asked_again_under_the_same_id() {
        let request = asked("Do it.", 1_000);
        let again = operator(vec![request.clone()], 5_000);
        let error = again.confirm("Do it.", "revise").unwrap_err();
        assert_eq!(id_of(error.as_ref()), request.id);
        assert!(again.changes().is_empty());
    }

    #[test]
    fn an_approval_is_used_once() {
        let request = approved(asked("Do it.", 1_000), 2_000);
        let used = operator(vec![request.clone()], 3_000);
        assert!(used.confirm("Do it.", "revise").unwrap());
        let spent = used.changes().remove(0);
        assert_eq!((spent.state, spent.used_ms), (ChatState::Used, Some(3_000)));
        // Stored as used, a second command finds nothing and asks anew.
        let again = operator(vec![spent], 4_000);
        let error = again.confirm("Do it.", "revise").unwrap_err();
        assert_ne!(id_of(error.as_ref()), request.id);
    }

    #[test]
    fn an_approval_for_another_action_does_not_match() {
        let request = approved(asked("Revise the policy to tree A.", 1_000), 2_000);
        for (presentation, word) in [
            ("Revise the policy to tree B.", "revise"),
            ("Revise the policy to tree A.", "attest"),
        ] {
            let other = operator(vec![request.clone()], 3_000);
            assert!(
                other.confirm(presentation, word).is_err(),
                "{presentation} {word}"
            );
            assert_eq!(other.changes()[0].state, ChatState::Pending);
        }
    }

    #[test]
    fn the_checkout_and_the_tree_are_part_of_the_action() {
        let request = approved(asked("Do it.", 1_000), 2_000);
        for (checkout, tree) in [("/r", "tree2"), ("/elsewhere", "tree1")] {
            let moved = ChatOperator::new(
                vec![request.clone()],
                checkout.into(),
                tree.into(),
                None,
                &Fixed(3_000),
            );
            assert!(
                moved.confirm("Do it.", "revise").is_err(),
                "{checkout} {tree}"
            );
        }
    }

    #[test]
    fn an_approval_expires_thirty_minutes_after_the_answer() {
        let request = approved(asked("Do it.", 0), 10_000);
        let edge = 10_000 + LIFETIME_MS;
        assert!(
            operator(vec![request.clone()], edge - 1)
                .confirm("Do it.", "revise")
                .unwrap()
        );
        let late = operator(vec![request], edge);
        assert!(late.confirm("Do it.", "revise").is_err());
        assert_eq!(late.changes()[0].state, ChatState::Pending);
    }

    #[test]
    fn a_reported_refusal_holds_for_the_same_words_on_any_tree() {
        let mut request = asked("Import a.", 1_000);
        request.word = "import".into();
        assert!(
            !refused(&[request.clone()], "/r", "import", "Import a."),
            "pending"
        );
        request.state = ChatState::Refused;
        request.decided_ms = Some(2_000);
        assert!(
            !refused(&[request.clone()], "/r", "import", "Import a."),
            "not yet reported"
        );
        request.state = ChatState::Closed;
        request.tree = "tree2".into();
        request.digest = Action {
            word: "import",
            presentation: "Import a.",
            checkout: "/r",
            tree: "tree2",
        }
        .digest();
        assert!(refused(&[request.clone()], "/r", "import", "Import a."));
        assert!(
            !refused(&[request.clone()], "/r", "import", "Import b."),
            "changed words"
        );
        assert!(
            !refused(&[request.clone()], "/other", "import", "Import a."),
            "another checkout"
        );
        assert!(
            !refused(&[request], "/r", "revise", "Import a."),
            "another command"
        );
    }

    #[test]
    fn a_refusal_is_reported_once() {
        let mut request = asked("Do it.", 1_000);
        request.state = ChatState::Refused;
        request.decided_ms = Some(2_000);
        let first = operator(vec![request], 3_000);
        assert!(!first.confirm("Do it.", "revise").unwrap());
        let closed = first.changes().remove(0);
        assert_eq!(closed.state, ChatState::Closed);
        let next = operator(vec![closed], 4_000);
        assert!(next.confirm("Do it.", "revise").is_err());
    }

    fn quote(request: &ChatApproval) -> String {
        format!("Approve {}? {}", request.id, request.summary)
    }

    fn question(request: &ChatApproval, answer: &str) -> Reply {
        Reply::Questions(vec![(quote(request), answer.to_owned())])
    }

    #[test]
    fn the_users_answer_to_a_question_that_quotes_the_request_decides_it() {
        let request = asked("Do it.\nRun: r", 1_000);
        let id = request.id.clone();
        let pending = [request.clone()];
        for (answer, expected) in [
            (format!("Approve {id}"), true),
            (format!("  approve   {id}. "), true),
            (format!("Deny {id}"), false),
            (format!("deny {id}"), false),
        ] {
            let judged = judge(&question(&request, &answer), &pending, 2_000);
            assert_eq!(judged.decided, vec![(id.clone(), expected)], "{answer}");
            assert!(judged.notes.is_empty());
        }
    }

    #[test]
    fn an_answer_that_is_not_exactly_approve_or_deny_decides_nothing() {
        let request = asked("Do it.", 1_000);
        let id = request.id.clone();
        for answer in [
            "Approve".to_owned(),
            "yes".to_owned(),
            format!("Approve {id}, Deny {id}"),
            format!("do not approve {id}"),
            format!("approve {id} but only the first half"),
            "Approve ap-00000000".to_owned(),
        ] {
            let judged = judge(
                &question(&request, &answer),
                std::slice::from_ref(&request),
                2_000,
            );
            assert!(judged.decided.is_empty(), "{answer}");
            assert_eq!(judged.notes.len(), 1, "{answer}");
        }
    }

    #[test]
    fn a_question_that_leaves_out_the_summary_does_not_count() {
        let request = asked("Do it.\nRun: r", 1_000);
        let reply = Reply::Questions(vec![(
            format!("May I proceed with {}?", request.id),
            format!("Approve {}", request.id),
        )]);
        let judged = judge(&reply, std::slice::from_ref(&request), 2_000);
        assert!(judged.decided.is_empty());
        assert!(judged.notes[0].contains("summary"), "{:?}", judged.notes);
    }

    #[test]
    fn a_question_that_does_not_name_the_request_is_ignored() {
        let request = asked("Do it.", 1_000);
        let reply = Reply::Questions(vec![(
            "Which color?".to_owned(),
            format!("Approve {}", request.id),
        )]);
        let judged = judge(&reply, &[request], 2_000);
        assert_eq!(judged, Judgement::default());
    }

    #[test]
    fn a_message_decides_only_when_it_is_exactly_approve_or_deny() {
        let request = asked("Do it.", 1_000);
        let id = request.id.clone();
        let pending = [request];
        let decided = |text: &str| judge(&Reply::Message(text.into()), &pending, 2_000).decided;
        assert_eq!(decided(&format!("approve {id}")), vec![(id.clone(), true)]);
        assert_eq!(decided(&format!("Deny {id}!")), vec![(id.clone(), false)]);
        assert!(decided(&format!("please approve {id} and also push")).is_empty());
        assert!(decided("approve").is_empty());
        assert!(decided("hello").is_empty());
    }

    #[test]
    fn an_answer_after_the_request_expired_decides_nothing() {
        let request = asked("Do it.", 0);
        let judged = judge(
            &question(&request, &format!("Approve {}", request.id)),
            &[request],
            LIFETIME_MS,
        );
        assert!(judged.decided.is_empty());
        assert!(judged.notes[0].contains("expired"));
    }

    #[test]
    fn only_a_pending_request_can_be_decided() {
        let used = {
            let mut request = approved(asked("Do it.", 0), 1);
            request.state = ChatState::Used;
            request
        };
        let judged = judge(
            &question(&used, &format!("Approve {}", used.id)),
            &[used],
            2,
        );
        assert_eq!(judged, Judgement::default());
    }

    #[test]
    fn an_identifier_inside_a_longer_word_is_not_a_mention() {
        assert!(mentions("approve ap-1a2b3c4d now", "ap-1a2b3c4d"));
        assert!(!mentions("approve ap-1a2b3c4d5 now", "ap-1a2b3c4d"));
        assert!(!mentions("approve xap-1a2b3c4d now", "ap-1a2b3c4d"));
        assert!(mentions("AP-1A2B3C4D", "ap-1a2b3c4d"));
    }

    #[test]
    fn a_new_request_after_an_answer_has_a_new_id() {
        let digest = "d";
        assert_ne!(request_id(digest, 1), request_id(digest, 2));
        assert_eq!(request_id(digest, 1), request_id(digest, 1));
    }

    #[test]
    fn the_summary_names_the_tree_by_a_short_prefix() {
        let tree = "9bb63332f9350ae08dea36b51f9383d593b3243c";
        let action = Action {
            word: "review",
            presentation: "Start a review?",
            checkout: "/r",
            tree,
        };
        assert_eq!(
            action.summary(),
            "Start a review? Checkout: /r. Tree: 9bb63332f935."
        );
        let other = Action {
            tree: "9bb63332f935ffffffffffffffffffffffffffff",
            ..action
        };
        assert_ne!(action.digest(), other.digest());
    }

    #[test]
    fn the_digest_separates_fields() {
        let a = Action {
            word: "ab",
            presentation: "c",
            checkout: "",
            tree: "",
        };
        let b = Action {
            word: "a",
            presentation: "bc",
            checkout: "",
            tree: "",
        };
        assert_ne!(a.digest(), b.digest());
    }

    #[test]
    fn a_short_review_question_does_not_reuse_approval_for_another_packet() {
        let question = "Release the independent review of sample?";
        let first = operator(Vec::new(), 1_000);
        let error = first
            .confirm_bound(question, "review", "packet-one")
            .unwrap_err();
        assert!(error.to_string().contains(question));
        assert!(!error.to_string().contains("packet-one"));
        assert!(error.to_string().contains(START_REVIEW));
        assert!(error.to_string().contains(KEEP_REVIEW_PENDING));
        let pending = first.changes().remove(0);
        let native_question = format!("{} {}", pending.id, pending.summary);
        for (label, expected) in [(START_REVIEW, true), (KEEP_REVIEW_PENDING, false)] {
            let reply = Reply::Questions(vec![(native_question.clone(), label.to_owned())]);
            assert_eq!(
                judge(&reply, std::slice::from_ref(&pending), 1_010).decided,
                [(pending.id.clone(), expected)]
            );
        }
        let approval = approved(pending, 1_010);
        let other = operator(vec![approval.clone()], 1_020);
        assert!(
            other
                .confirm_bound(question, "review", "packet-two")
                .is_err()
        );
        let same = operator(vec![approval], 1_020);
        assert!(
            same.confirm_bound(question, "review", "packet-one")
                .unwrap()
        );
    }

    // A group: one request for each item, decided by one multiple choice.

    fn items() -> Vec<Choice> {
        ["t-1", "t-2", "t-3"]
            .iter()
            .map(|label| Choice {
                label: (*label).to_owned(),
                text: format!("Reply to thread {label}.\nbody of {label}"),
            })
            .collect()
    }

    fn group(now: u64) -> Vec<ChatApproval> {
        let operator = operator(Vec::new(), now);
        assert!(operator.choose("Approve replies.", &items()).is_err());
        operator.changes()
    }

    fn group_question(requests: &[ChatApproval], answer: &str) -> Reply {
        let mut question = String::from("Which replies may I post?");
        for request in requests {
            question.push_str(&format!(" {}: {}", request.id, request.summary));
        }
        Reply::Questions(vec![(question, answer.to_owned())])
    }

    fn option(request: &ChatApproval, label: &str) -> String {
        approve_label(&request.id, label)
    }

    #[test]
    fn a_group_asks_for_each_item_alone_in_one_request_text() {
        let operator = operator(Vec::new(), 1_000);
        let text = operator
            .choose("Approve replies.", &items())
            .unwrap_err()
            .to_string();
        let requests = operator.changes();
        assert_eq!(requests.len(), 3);
        for (request, label) in requests.iter().zip(["t-1", "t-2", "t-3"]) {
            assert!(text.contains(&option(request, label)), "{text}");
            assert!(text.contains(&request.summary), "{text}");
            assert!(request.summary.contains(&format!("body of {label}")));
        }
        assert!(
            text.contains(REJECT_ALL) && text.contains("multiple choice"),
            "{text}"
        );
        assert_eq!(
            requests
                .iter()
                .map(|r| &r.digest)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            3,
            "each request binds its own text"
        );
        // Asking again leaves the same requests, not new ones.
        let again = super::ChatOperator::new(
            requests.clone(),
            "/r".into(),
            "tree1".into(),
            Some("run1".into()),
            &Fixed(2_000),
        );
        assert!(again.choose("Approve replies.", &items()).is_err());
        assert!(again.changes().is_empty());
    }

    #[test]
    fn the_replies_selected_are_approved_and_the_others_rejected() {
        let requests = group(1_000);
        let answer = format!(
            "{}, {}",
            option(&requests[0], "t-1"),
            option(&requests[2], "t-3")
        );
        let judged = judge(&group_question(&requests, &answer), &requests, 2_000);
        assert_eq!(
            judged.decided,
            vec![
                (requests[0].id.clone(), true),
                (requests[1].id.clone(), false),
                (requests[2].id.clone(), true),
            ]
        );
        assert!(judged.notes.is_empty(), "{:?}", judged.notes);
    }

    #[test]
    fn reject_all_rejects_every_reply_and_cannot_be_mixed_with_an_approval() {
        let requests = group(1_000);
        let judged = judge(&group_question(&requests, REJECT_ALL), &requests, 2_000);
        assert_eq!(
            judged.decided,
            requests
                .iter()
                .map(|r| (r.id.clone(), false))
                .collect::<Vec<_>>()
        );
        let mixed = format!("{REJECT_ALL}, {}", option(&requests[0], "t-1"));
        let judged = judge(&group_question(&requests, &mixed), &requests, 2_000);
        assert!(judged.decided.is_empty());
        assert_eq!(judged.notes.len(), 3);
    }

    #[test]
    fn a_group_answer_that_is_not_an_offered_option_decides_nothing() {
        let requests = group(1_000);
        let own = format!("{}, ship them all", option(&requests[0], "t-1"));
        for answer in ["ship them all", "", own.as_str()] {
            let judged = judge(&group_question(&requests, answer), &requests, 2_000);
            assert!(judged.decided.is_empty(), "{answer}");
            assert_eq!(judged.notes.len(), 3, "{answer}");
        }
    }

    #[test]
    fn a_reply_the_question_did_not_quote_in_full_is_not_decided_with_the_group() {
        let requests = group(1_000);
        let mut reply = group_question(&requests[..2], &option(&requests[0], "t-1"));
        let Reply::Questions(answers) = &mut reply else {
            unreachable!()
        };
        // The third request is named but its summary is left out.
        answers[0].0.push_str(&format!(" {}", requests[2].id));
        let judged = judge(&reply, &requests, 2_000);
        assert_eq!(
            judged.decided,
            vec![
                (requests[0].id.clone(), true),
                (requests[1].id.clone(), false)
            ]
        );
        assert_eq!(judged.notes.len(), 1);
        assert!(judged.notes[0].contains("summary"));
    }

    #[test]
    fn an_option_label_holds_no_comma_and_one_word_of_label() {
        assert_eq!(approve_label("ap-1", "t-1"), "Approve ap-1 for t-1");
        assert_eq!(approve_label("ap-1", "a, b c"), "Approve ap-1 for a-b-c");
        assert_eq!(approve_label("ap-1", ""), "Approve ap-1");
    }

    #[test]
    fn a_group_runs_only_when_every_item_has_a_verdict_and_spends_each_once() {
        let requests = group(1_000);
        let decide = |request: &ChatApproval, state| {
            let mut request = request.clone();
            request.state = state;
            request.decided_ms = Some(1_500);
            request
        };
        // One approved, one refused, one still unanswered: ask, spend nothing.
        let partial = vec![
            decide(&requests[0], ChatState::Approved),
            decide(&requests[1], ChatState::Refused),
            requests[2].clone(),
        ];
        let operator = super::ChatOperator::new(
            partial,
            "/r".into(),
            "tree1".into(),
            Some("run1".into()),
            &Fixed(2_000),
        );
        let text = operator
            .choose("Approve replies.", &items())
            .unwrap_err()
            .to_string();
        assert!(
            text.contains(&requests[2].id) && !text.contains(&requests[0].id),
            "{text}"
        );
        assert!(operator.changes().is_empty());
        // Every item decided: each verdict is read, the approval used and the refusal closed.
        let all = vec![
            decide(&requests[0], ChatState::Approved),
            decide(&requests[1], ChatState::Refused),
            decide(&requests[2], ChatState::Approved),
        ];
        let operator = super::ChatOperator::new(
            all,
            "/r".into(),
            "tree1".into(),
            Some("run1".into()),
            &Fixed(2_000),
        );
        assert_eq!(
            operator.choose("Approve replies.", &items()).unwrap(),
            [Some(true), Some(false), Some(true)]
        );
        let states: Vec<_> = operator.changes().iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [ChatState::Used, ChatState::Closed, ChatState::Used]
        );
    }
}
