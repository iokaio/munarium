// SPDX-License-Identifier: Apache-2.0
//! The side that asks. Each search Server is tried once, the free one first.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use munarium_datastore::records::ChunkRecord;
use munarium_retrieval::executor::ArtifactExecution;
use munarium_retrieval::groups::{self, Division, Given, Groups, KnownFigures, PartAnswer, Step};
use munarium_retrieval::holders::{IndexHolders, IndexQuery, Unanswered};
use munarium_search_wire::v1::{
    search_client::SearchClient, PartReply, PartRequest, QueryReply, QueryRequest, ReadyReply,
    ReadyRequest,
};
use munarium_store_pg::search_servers::SearchServer as LiveServer;
use prost::Message;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use tonic::{Code, Status};

use super::{Calls, Files, FILES, GROUPS, REPLY_BYTES, REQUEST_BYTES, SERVERS};

/// A connection is replaced after this time, and the certificates are read
/// again for the new one.
const RENEW: Duration = Duration::from_secs(5 * 60);
/// A search Server that did not respond is asked last for this time. Then one
/// question finds out whether it is back.
const REST: Duration = Duration::from_secs(5);

pub(crate) struct SearchServers {
    pub(super) servers: Vec<SearchServer>,
    /// As [`Calls::lists`].
    lists: Vec<Divided>,
    /// The places in `servers` of those that hold every index.
    whole: Vec<usize>,
    /// As [`Calls::complete`].
    complete: Arc<AtomicBool>,
    figures: KnownFigures,
    files: Files,
}

/// The artifacts are divided over groups of search Servers.
struct Divided {
    division: Division,
    /// The name of each group and the places of its members in `servers`.
    groups: Vec<(String, Vec<usize>)>,
}

/// The groups of one list.
struct Asked<'a> {
    servers: &'a SearchServers,
    list: &'a Divided,
}

/// Search Servers that can answer together.
enum Way<'a> {
    /// Each one holds every index.
    Whole,
    Groups(Asked<'a>),
}

pub(super) struct SearchServer {
    origin: String,
    pub(super) open: AtomicUsize,
    link: Mutex<Link>,
}

#[derive(Default)]
struct Link {
    channel: Option<(Instant, Channel)>,
    failed: Option<Instant>,
}

/// Whether a search Server itself refused with this code.
fn responded(code: Code) -> bool {
    matches!(
        code,
        Code::InvalidArgument
            | Code::OutOfRange
            | Code::ResourceExhausted
            | Code::FailedPrecondition
    )
}

/// The class of a failed question and what is at its root, as a certificate
/// that is not accepted or a connection that is refused.
fn cause(status: &Status) -> String {
    let mut root = None;
    let mut next = std::error::Error::source(status);
    while let Some(error) = next {
        root = Some(error.to_string());
        next = error.source();
    }
    let root = root.unwrap_or_else(|| status.message().to_owned());
    format!("{:?}: {root}", status.code())
}

/// Every origin and the files can be used now.
pub(super) fn check(calls: &Calls) -> Result<(), String> {
    let key = match calls.lists.is_empty() {
        true => SERVERS,
        false => GROUPS,
    };
    for origin in &calls.servers {
        endpoint(origin, &calls.files).map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(())
}

fn endpoint(origin: &str, files: &Files) -> Result<Endpoint, String> {
    let wrong = || format!("'{origin}' must be an HTTPS origin without credentials");
    let endpoint = Endpoint::from_shared(origin.to_owned()).map_err(|_| wrong())?;
    let uri = endpoint.uri();
    if uri.scheme_str() != Some("https")
        || uri.host().is_none()
        || uri.path() != "/"
        || uri.query().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err(wrong());
    }
    let read = |path: &str, key: &str| std::fs::read(path).map_err(|e| format!("{key}: {e}"));
    let [ca, cert, key] = FILES;
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(read(&files.ca, ca)?))
        .identity(Identity::from_pem(
            read(&files.cert, cert)?,
            read(&files.key, key)?,
        ));
    endpoint
        .connect_timeout(Duration::from_secs(2))
        .tcp_nodelay(true)
        // A machine that is lost closes no connection.
        .http2_keep_alive_interval(Duration::from_secs(5))
        .keep_alive_timeout(Duration::from_secs(3))
        .tls_config(tls)
        .map_err(|_| format!("{ca}, {cert} or {key} holds no usable certificate or key"))
}

impl SearchServers {
    pub(crate) fn new(calls: Calls) -> Self {
        let place = |origin: &String| calls.servers.iter().position(|known| known == origin);
        let lists = calls.lists.iter().map(|list| Divided {
            division: list.division.clone(),
            groups: list
                .groups
                .iter()
                .map(|group| {
                    let origins = group.servers.iter().map(|server| &server.origin);
                    (group.name.clone(), origins.filter_map(place).collect())
                })
                .collect(),
        });
        let lists = lists.collect();
        let whole = calls.whole.iter().filter_map(place).collect();
        let servers = calls.servers.into_iter().map(|origin| SearchServer {
            origin,
            open: AtomicUsize::new(0),
            link: Mutex::default(),
        });
        Self {
            servers: servers.collect(),
            lists,
            whole,
            complete: calls.complete,
            figures: KnownFigures::new(calls.figures_bytes),
            files: calls.files,
        }
    }

    /// For each list and each of its groups, how many of the search Servers that
    /// it names say that they are ready. Those of another group do not count,
    /// and neither does one that does not answer this Server.
    pub(super) async fn ready(self: &Arc<Self>) -> Vec<Vec<usize>> {
        let mut asked = tokio::task::JoinSet::new();
        for (list, divided) in self.lists.iter().enumerate() {
            for (group, (name, members)) in divided.groups.iter().enumerate() {
                for server in members {
                    let (servers, server, name) = (Arc::clone(self), *server, name.clone());
                    let division = divided.division.digest().to_owned();
                    asked.spawn(async move {
                        let question = ReadyRequest { division };
                        let server = servers.servers.get(server)?;
                        let answer = server.ask(&servers.files, question);
                        let answer = tokio::time::timeout(REST, answer).await.ok()?.ok()?;
                        (answer.ready && answer.group == name).then_some((list, group))
                    });
                }
            }
        }
        let lists = self.lists.iter();
        let mut ready: Vec<Vec<usize>> = lists.map(|list| vec![0; list.groups.len()]).collect();
        while let Some(answer) = asked.join_next().await {
            if let Ok(Some((list, group))) = answer {
                if let Some(count) = ready.get_mut(list).and_then(|all| all.get_mut(group)) {
                    *count += 1;
                }
            }
        }
        ready
    }

    /// Each group that has a live search Server: its name and the places of its
    /// members. Those that hold every index count as one group.
    pub(super) fn awaited(&self, live: &[LiveServer]) -> Vec<(String, Vec<usize>)> {
        let mut all: Vec<(String, Vec<usize>)> = Vec::new();
        for list in &self.lists {
            let id = format!("{}:{}", list.division.name(), list.division.digest());
            for (name, members) in &list.groups {
                let here = live
                    .iter()
                    .any(|s| s.group.as_ref() == Some(name) && s.lists.contains(&id));
                let group = (format!("search group {name}"), members.clone());
                if here && !all.contains(&group) {
                    all.push(group);
                }
            }
        }
        if !self.whole.is_empty() && live.iter().any(|s| s.group.is_none()) {
            let name = "the search Servers that hold every index";
            all.push((name.into(), self.whole.clone()));
        }
        all
    }

    /// Those of `members` that do not answer on the search port, each with the
    /// cause. A refusal of the question is an answer too: both sides accepted
    /// the certificates.
    pub(super) async fn silent(
        self: &Arc<Self>,
        members: &BTreeSet<usize>,
    ) -> BTreeMap<usize, String> {
        let mut asked = tokio::task::JoinSet::new();
        for &at in members {
            let servers = Arc::clone(self);
            asked.spawn(async move {
                let Some(server) = servers.servers.get(at) else {
                    return (at, Some("no such search Server".to_owned()));
                };
                let division = String::new();
                let question = server.ask(&servers.files, ReadyRequest { division });
                let why = match tokio::time::timeout(REST, question).await {
                    Ok(Ok(_)) => None,
                    Ok(Err(status)) if responded(status.code()) => None,
                    Ok(Err(status)) => Some(cause(&status)),
                    Err(_) => Some("no answer in time".to_owned()),
                };
                (at, why)
            });
        }
        // A task that ends without a result counts as no answer.
        let ended = "the question was not asked".to_owned();
        let mut silent: BTreeMap<usize, String> =
            members.iter().map(|&at| (at, ended.clone())).collect();
        while let Some(done) = asked.join_next().await {
            match done {
                Ok((at, Some(why))) => {
                    silent.insert(at, why);
                }
                Ok((at, None)) => {
                    silent.remove(&at);
                }
                Err(error) => tracing::error!(%error, "a question to a search Server failed"),
            }
        }
        silent
    }

    /// The address of a search Server, for a message.
    pub(super) fn origin(&self, at: usize) -> &str {
        self.servers.get(at).map_or("", |server| &server.origin)
    }

    /// The order in which they are asked. While something changes there are
    /// two, and the first one has every part open.
    fn ways(&self) -> Vec<Way<'_>> {
        let groups = self.lists.iter().map(|list| {
            Way::Groups(Asked {
                servers: self,
                list,
            })
        });
        let whole = (!self.whole.is_empty()).then_some(Way::Whole);
        let mut ways: Vec<_> = groups.chain(whole).collect();
        if !self.complete.load(Relaxed) {
            ways.reverse();
        }
        ways
    }

    /// Working ones first, then the one with the fewest open questions of this
    /// process. Equals keep to one order for each index, so that not all of
    /// them have to hold every index open.
    fn order(&self, members: &[usize], index_version_id: &str) -> Vec<&SearchServer> {
        let members = members.iter().filter_map(|at| self.servers.get(*at));
        let mut order: Vec<_> = members
            .map(|server| {
                let mut hash = DefaultHasher::new();
                (index_version_id, &server.origin).hash(&mut hash);
                let open = server.open.load(Relaxed);
                ((server.rests(), open, hash.finish()), server)
            })
            .collect();
        order.sort_by_key(|(rank, _)| *rank);
        order.into_iter().map(|(_, server)| server).collect()
    }

    /// The first answer of a search Server that holds the artifacts. `read` is
    /// `None` for an answer to something else.
    async fn first<Q: Question, T>(
        &self,
        members: &[usize],
        query: &IndexQuery,
        question: Q,
        read: impl Fn(Q::Answer) -> Option<T>,
    ) -> Result<T, Unanswered> {
        let bytes = question.encoded_len();
        if bytes > REQUEST_BYTES {
            return Err(Unanswered::Refused(format!(
                "the search has {bytes} bytes, and {REQUEST_BYTES} is the most that a search \
                 Server accepts"
            )));
        }
        let mut busy = false;
        let order = self.order(members, query.index_version_id());
        for server in &order {
            let status = match server.ask(&self.files, question.clone()).await {
                Ok(reply) => match read(reply) {
                    Some(found) => return Ok(found),
                    None => Status::data_loss("the answer is not for this question"),
                },
                Err(status) => status,
            };
            match status.code() {
                // The second Server could only say the same.
                Code::InvalidArgument | Code::OutOfRange => {
                    return Err(Unanswered::Refused(status.message().to_owned()));
                }
                Code::ResourceExhausted => busy = true,
                code => tracing::warn!(
                    server = %server.origin, %code, error = status.message(),
                    index_version_id = %query.index_version_id(),
                    "a search Server gave no answer"
                ),
            }
        }
        if busy {
            return Err(Unanswered::Busy);
        }
        Err(Unanswered::NotHeld(format!(
            "none of the {} search Servers holds the index and can be reached",
            order.len()
        )))
    }

    async fn part(
        &self,
        members: &[usize],
        query: &IndexQuery,
        step: &Step,
    ) -> Result<PartAnswer, Unanswered> {
        let question = super::wire::part_question(query, step);
        let read = |reply| super::wire::part(&query.artifacts, reply);
        self.first(members, query, question, read).await
    }

    async fn whole_passages(
        &self,
        index: &IndexQuery,
        wanted: &[(usize, String)],
    ) -> Result<HashMap<String, (usize, ChunkRecord)>, Unanswered> {
        let ids: Vec<String> = wanted.iter().map(|(_, id)| id.clone()).collect();
        let step = Step::Read(ids.clone());
        match self.part(&self.whole, index, &step).await?.given {
            Given::Passages(found) if found.len() == ids.len() => {
                let found = ids.into_iter().zip(found);
                Ok(found.filter_map(|(id, one)| Some((id, one?))).collect())
            }
            _ => Err(Unanswered::NotHeld(
                "a search Server answered another question".into(),
            )),
        }
    }
}

impl Asked<'_> {
    fn members(&self, group: usize) -> &[usize] {
        let group = self.list.groups.get(group);
        group.map_or(&[], |(_, members)| members)
    }

    /// `query` for holders that know this list.
    fn named(&self, query: &IndexQuery) -> IndexQuery {
        IndexQuery {
            division: Some(self.list.division.digest().to_owned()),
            ..query.clone()
        }
    }

    async fn search(&self, query: &IndexQuery) -> Result<ArtifactExecution, Unanswered> {
        let (division, servers) = (&self.list.division, self.servers);
        let query = self.named(query);
        // One group answers for an index that it holds completely.
        let [(group, _)] = division.divide(&query.artifacts)[..] else {
            return groups::search(self, division, &query, &servers.figures).await;
        };
        let question = super::wire::question(&query);
        let read = |reply| super::wire::execution(&query.artifacts, reply);
        let members = self.members(group);
        let found = servers.first(members, &query, question, read).await;
        found.map_err(|why| match why {
            Unanswered::NotHeld(why) => {
                let name = self.list.groups.get(group).map_or("", |(name, _)| name);
                Unanswered::NotHeld(format!("search group {name}: {why}"))
            }
            other => other,
        })
    }
}

fn nobody<T>() -> Result<T, Unanswered> {
    Err(Unanswered::NotHeld("no search Server is known".into()))
}

/// Whether those that are asked next can answer instead.
fn elsewhere<T>(answer: &Result<T, Unanswered>) -> bool {
    matches!(answer, Err(Unanswered::NotHeld(_)))
}

#[async_trait::async_trait]
impl IndexHolders for SearchServers {
    async fn search(&self, query: IndexQuery) -> Result<ArtifactExecution, Unanswered> {
        let mut first = None;
        for way in self.ways() {
            let answer = match way {
                Way::Groups(list) => list.search(&query).await,
                Way::Whole => {
                    let question = super::wire::question(&query);
                    let read = |reply| super::wire::execution(&query.artifacts, reply);
                    self.first(&self.whole, &query, question, read).await
                }
            };
            if !elsewhere(&answer) {
                return answer;
            }
            first.get_or_insert(answer);
        }
        first.unwrap_or_else(nobody)
    }

    async fn passages(
        &self,
        index: IndexQuery,
        wanted: Vec<(usize, String)>,
    ) -> Result<HashMap<String, (usize, ChunkRecord)>, Unanswered> {
        let mut first = None;
        for way in self.ways() {
            let answer = match way {
                Way::Groups(list) => {
                    let index = list.named(&index);
                    groups::read(&list, &list.list.division, &index, &wanted).await
                }
                Way::Whole => self.whole_passages(&index, &wanted).await,
            };
            if !elsewhere(&answer) {
                return answer;
            }
            first.get_or_insert(answer);
        }
        first.unwrap_or_else(nobody)
    }
}

#[async_trait::async_trait]
impl Groups for Asked<'_> {
    async fn ask(
        &self,
        group: usize,
        query: &IndexQuery,
        step: &Step,
    ) -> Result<PartAnswer, Unanswered> {
        self.servers.part(self.members(group), query, step).await
    }
}

/// One of the calls that a search Server answers.
trait Question: Message + Clone {
    type Answer: Send;

    fn send(
        request: tonic::Request<Self>,
        to: SearchClient<Channel>,
    ) -> impl Future<Output = Result<tonic::Response<Self::Answer>, Status>> + Send;
}

impl Question for QueryRequest {
    type Answer = QueryReply;

    async fn send(
        request: tonic::Request<Self>,
        mut to: SearchClient<Channel>,
    ) -> Result<tonic::Response<QueryReply>, Status> {
        to.query(request).await
    }
}

impl Question for PartRequest {
    type Answer = PartReply;

    async fn send(
        request: tonic::Request<Self>,
        mut to: SearchClient<Channel>,
    ) -> Result<tonic::Response<PartReply>, Status> {
        to.part(request).await
    }
}

impl Question for ReadyRequest {
    type Answer = ReadyReply;

    async fn send(
        request: tonic::Request<Self>,
        mut to: SearchClient<Channel>,
    ) -> Result<tonic::Response<ReadyReply>, Status> {
        to.ready(request).await
    }
}

/// One open question. It also ends when its caller goes away.
struct Open<'a>(&'a AtomicUsize);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl SearchServer {
    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        self.link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rests(&self) -> bool {
        let mut link = self.link();
        match link.failed {
            None => false,
            Some(at) if at.elapsed() < REST => true,
            // This question finds out. The next ones still go elsewhere.
            Some(_) => {
                link.failed = Some(Instant::now());
                false
            }
        }
    }

    fn channel(&self, files: &Files) -> Result<Channel, String> {
        let mut link = self.link();
        if let Some((since, channel)) = &link.channel {
            if since.elapsed() < RENEW {
                return Ok(channel.clone());
            }
        }
        let channel = endpoint(&self.origin, files)?.connect_lazy();
        link.channel = Some((Instant::now(), channel.clone()));
        Ok(channel)
    }

    async fn ask<Q: Question>(&self, files: &Files, question: Q) -> Result<Q::Answer, Status> {
        self.open.fetch_add(1, Relaxed);
        let _open = Open(&self.open);
        let asked = async {
            let channel = self.channel(files).map_err(Status::unavailable)?;
            let mut request = tonic::Request::new(question);
            if let Some(context) = munarium_providers::request_context::current() {
                let mut headers = axum::http::HeaderMap::new();
                context.write(&mut headers);
                *request.metadata_mut() = tonic::metadata::MetadataMap::from_headers(headers);
            }
            let client = SearchClient::new(channel)
                .max_encoding_message_size(REQUEST_BYTES)
                .max_decoding_message_size(REPLY_BYTES);
            Q::send(request, client).await
        };
        let answer = asked.await.map(tonic::Response::into_inner);
        let heard = !answer
            .as_ref()
            .is_err_and(|status| !responded(status.code()));
        let mut link = self.link();
        if heard {
            link.failed = None;
        } else {
            link.failed = Some(Instant::now());
            link.channel = None;
        }
        answer
    }
}
