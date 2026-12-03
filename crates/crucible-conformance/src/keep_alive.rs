//! Idle connections of the store's pool against a real server: how many connections a sequence of reads opens,
//! counted at `Net::connect`, and what a read does when its connection cannot be opened.
//!
//! The server keeps an idle connection for its `keep_alive_timeout` (10 s in the configuration file of 26.3, 30 s
//! in that of 26.8). A pool that drops idle connections sooner makes every read after a pause open a new one.

use std::fmt::Write as _;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use crucible_env::metrics::registry;
use crucible_env::{
    Clock, Env, Instant, Listener, Net, NetError, StoreHealth, Stream, TelemetryStore, TlsRoots,
};
use crucible_schema::ServiceIdentity;
use crucible_store_clickhouse::{ClickHouseStore, StoreConfig};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{Ctx, expect, statement};

/// The pause between two reads: longer than the 2 s the pool used to keep an idle connection, shorter than the
/// server's keep-alive timeout on every version of the matrix.
const GAP: Duration = Duration::from_secs(3);
/// Reads in the sequence.
const READS: u64 = 3;
/// The pool keeps an idle connection for the server's timeout less this.
const MARGIN: Duration = Duration::from_secs(1);
/// Diagnosis: runs of the row's sequence on fresh stores, and how many of them pause.
const TRIALS: usize = 40;
const PAUSED_TRIALS: usize = 3;

/// What one connection opened through a [`CountingNet`] has done.
#[derive(Debug)]
struct Conn {
    /// When it opened, in nanoseconds of the environment's clock.
    opened: u64,
    /// Bytes written to it.
    written: AtomicU64,
    /// When it last wrote, in nanoseconds; 0 before its first write.
    last_write: AtomicU64,
    /// When it ended, in nanoseconds; 0 while it is open.
    ended: AtomicU64,
    /// How it ended: 1 end of stream from the server, 2 an error, 3 dropped.
    how: AtomicU8,
}

/// A connection's stream, which records what it does in its [`Conn`].
#[derive(Debug)]
struct Tracked {
    io: Stream,
    conn: Arc<Conn>,
    clock: Arc<dyn Clock>,
}

impl Tracked {
    fn end(&self, how: u8) {
        let now = self.clock.now().nanos().max(1);
        if self
            .conn
            .ended
            .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            self.conn.how.store(how, Ordering::Relaxed);
        }
    }

    fn wrote(&self, n: usize) {
        if n > 0 {
            self.conn.written.fetch_add(n as u64, Ordering::Relaxed);
            self.conn
                .last_write
                .store(self.clock.now().nanos().max(1), Ordering::Relaxed);
        }
    }
}

impl AsyncRead for Tracked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let (before, room) = (buf.filled().len(), buf.remaining());
        let poll = Pin::new(&mut self.io).poll_read(cx, buf);
        match &poll {
            Poll::Ready(Ok(())) if room > 0 && buf.filled().len() == before => self.end(1),
            Poll::Ready(Err(_)) => self.end(2),
            _ => {}
        }
        poll
    }
}

impl AsyncWrite for Tracked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.io).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = &poll {
            self.wrote(*n);
        }
        poll
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        if let Poll::Ready(Ok(n)) = &poll {
            self.wrote(*n);
        }
        poll
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.end(3);
    }
}

/// A `Net` that counts the connections opened and the names resolved through it, and can fail the next
/// resolutions, so that a statement fails before any byte of it is sent.
#[derive(Debug)]
struct CountingNet {
    inner: Arc<dyn Net>,
    clock: Arc<dyn Clock>,
    connects: AtomicU64,
    resolves: AtomicU64,
    failing_resolves: AtomicU64,
    conns: Mutex<Vec<Arc<Conn>>>,
}

impl CountingNet {
    fn connects(&self) -> u64 {
        self.connects.load(Ordering::Relaxed)
    }

    fn resolves(&self) -> u64 {
        self.resolves.load(Ordering::Relaxed)
    }

    fn conns(&self) -> Vec<Arc<Conn>> {
        self.conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Net for CountingNet {
    async fn listen(&self, addr: SocketAddr) -> Result<Box<dyn Listener>, NetError> {
        self.inner.listen(addr).await
    }

    async fn connect(&self, addr: SocketAddr, deadline: Instant) -> Result<Stream, NetError> {
        // Only a connection that opened counts: a name can resolve to an address that refuses (`localhost` to
        // `::1` beside `127.0.0.1`), and the connector then tries the next one.
        let stream = self.inner.connect(addr, deadline).await?;
        self.connects.fetch_add(1, Ordering::Relaxed);
        let conn = Arc::new(Conn {
            opened: self.clock.now().nanos(),
            written: AtomicU64::new(0),
            last_write: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            how: AtomicU8::new(0),
        });
        self.conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&conn));
        Ok(Stream::new(Tracked {
            io: stream,
            conn,
            clock: Arc::clone(&self.clock),
        }))
    }

    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, NetError> {
        self.resolves.fetch_add(1, Ordering::Relaxed);
        let fail = self
            .failing_resolves
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok();
        if fail {
            return Err(NetError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{host} did not resolve (a failure the conformance row injected)"),
            )));
        }
        self.inner.resolve(host).await
    }

    async fn tls_connect(
        &self,
        stream: Stream,
        server_name: &str,
        roots: &TlsRoots,
    ) -> Result<Stream, NetError> {
        self.inner.tls_connect(stream, server_name, roots).await
    }
}

/// A store over `ctx`'s environment whose network is counted. Its ids come from a stream of their own.
fn counted_store(ctx: &Ctx, config: StoreConfig) -> (ClickHouseStore, Arc<CountingNet>) {
    let env = &ctx.env;
    let net = Arc::new(CountingNet {
        inner: Arc::clone(&env.net),
        clock: Arc::clone(&env.clock),
        connects: AtomicU64::new(0),
        resolves: AtomicU64::new(0),
        failing_resolves: AtomicU64::new(0),
        conns: Mutex::new(Vec::new()),
    });
    let counted = Env::new(
        Arc::clone(&env.clock),
        env.rng.fork("crucible-conformance/keep-alive"),
        Arc::clone(&env.spawner),
        Arc::clone(&env.disk),
        Arc::clone(&net) as Arc<dyn Net>,
        Arc::clone(&env.metrics),
    );
    (ClickHouseStore::new(counted, config), net)
}

async fn read(store: &ClickHouseStore) -> Result<()> {
    match store.health().await {
        StoreHealth::Healthy => Ok(()),
        StoreHealth::Unavailable { reason } => bail!("a read failed: {reason}"),
    }
}

/// The server's `keep_alive_timeout`.
async fn server_keep_alive(ctx: &Ctx) -> Result<Duration> {
    let secs = ctx
        .admin_count("SELECT value FROM system.server_settings WHERE name = 'keep_alive_timeout'")
        .await?;
    Ok(Duration::from_secs(secs))
}

/// Connections the store metric has counted, over every store of the environment.
fn metric(ctx: &Ctx) -> u64 {
    ctx.env
        .metrics
        .counter(&registry::CLICKHOUSE_CONNECTIONS_OPENED, &[])
        .get()
}

/// After startup detection, reads [`GAP`] apart share one connection: the first may open it, and every later
/// read finds it in the pool. Measured as the connections opened at `Net::connect` by the reads after a pause.
pub(crate) async fn reuse(ctx: &Ctx) -> Result<String> {
    let keep_alive = server_keep_alive(ctx).await?;
    let (store, net) = counted_store(ctx, ctx.config.clone());
    store.detect().await.context("detect")?;
    let idle = store.idle_timeout();
    expect(idle == keep_alive.saturating_sub(MARGIN), || {
        format!(
            "after detection the pool keeps an idle connection for {idle:?}; the server keeps one for \
             {keep_alive:?}"
        )
    })?;
    let start = net.connects();
    read(&store).await?;
    let first = net.connects() - start;
    for _ in 1..READS {
        ctx.env.clock.sleep(GAP).await;
        read(&store).await?;
    }
    let later = net.connects() - start - first;
    let (gap, paused) = (GAP.as_secs(), READS - 1);
    expect(later == 0, || {
        format!(
            "the {paused} reads after a {gap} s pause opened {later} connections: the pool drops an idle \
             connection sooner than the server does"
        )
    })?;
    Ok(format!(
        "the server keeps idle connections for {keep_alive:?} and the pool for {idle:?}; of {READS} reads {gap} s \
         apart the first opened {first} connections and the {paused} after a pause opened none"
    ))
}

/// Diagnosis: seconds from `base` to `nanos`, signed.
fn offset(nanos: u64, base: u64) -> f64 {
    (i128::from(nanos) - i128::from(base)) as f64 / 1e9
}

/// Diagnosis: every connection of a store, relative to `base`, with the bytes each had written at `before`.
fn describe(conns: &[Arc<Conn>], base: u64, before: &[u64]) -> String {
    let mut out = String::new();
    for (n, conn) in conns.iter().enumerate() {
        let written = conn.written.load(Ordering::Relaxed);
        let earlier = before.get(n).copied();
        let carried = match earlier {
            Some(earlier) if written > earlier => " CARRIED READ 2",
            None => " NEW",
            _ => "",
        };
        let _ = write!(
            out,
            "#{n} opened {:+.3}s wrote {}B before read 2, {written}B now{carried}",
            offset(conn.opened, base),
            earlier.unwrap_or(0),
        );
        let last = conn.last_write.load(Ordering::Relaxed);
        if last > 0 {
            let _ = write!(out, ", last write {:+.3}s", offset(last, base));
        }
        let ended = conn.ended.load(Ordering::Relaxed);
        if ended > 0 {
            let how = match conn.how.load(Ordering::Relaxed) {
                1 => "end of stream",
                2 => "error",
                _ => "dropped",
            };
            let _ = write!(out, ", ended {:+.3}s by {how}", offset(ended, base));
        } else {
            out.push_str(", open");
        }
        out.push_str("; ");
    }
    out
}

/// Diagnosis: one run of the row's sequence on a fresh store, and whether its second read opened other than one
/// connection.
async fn trial(
    ctx: &Ctx,
    idle: Duration,
    keep_alive: Duration,
    paused: &mut usize,
) -> Result<(String, usize, bool)> {
    let (store, net) = counted_store(
        ctx,
        StoreConfig {
            idle_timeout: Some(idle),
            ..ctx.config.clone()
        },
    );
    store.detect().await.context("detect")?;
    let detected = net.connects();
    read(&store).await?;
    let first = net.connects() - detected;
    let base = ctx.env.clock.now().nanos();
    let at_pause = net.conns();
    let unused = at_pause
        .iter()
        .filter(|c| c.written.load(Ordering::Relaxed) == 0 && c.ended.load(Ordering::Relaxed) == 0)
        .count();
    let mut line = format!(
        "detect opened {detected}, read 1 opened {first}, {} at the pause of which {unused} never written",
        at_pause.len()
    );
    if *paused > 0 && (unused == 0 || *paused >= PAUSED_TRIALS) {
        return Ok((line, unused, false));
    }
    *paused += 1;
    ctx.env
        .clock
        .sleep(keep_alive + Duration::from_secs(2))
        .await;
    let before: Vec<u64> = net
        .conns()
        .iter()
        .map(|c| c.written.load(Ordering::Relaxed))
        .collect();
    let start = net.connects();
    let read2 = ctx.env.clock.now().nanos();
    let result = read(&store).await;
    let opened = net.connects() - start;
    let _ = write!(
        line,
        "; read 2 at {:+.3}s opened {opened} ({}): {}",
        offset(read2, base),
        match &result {
            Ok(()) => "succeeded".to_owned(),
            Err(error) => format!("{error:#}"),
        },
        describe(&net.conns(), base, &before)
    );
    Ok((line, unused, opened != 1))
}

/// Diagnosis: the server's `host:port` from the store's url.
async fn server_addresses(ctx: &Ctx) -> Result<(Vec<IpAddr>, u16, String)> {
    let url = ctx.config.url.as_str();
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = authority.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = authority
        .rsplit_once(':')
        .context("the url names no port")?;
    let port: u16 = port.parse()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => ctx.env.net.resolve(host).await?,
    };
    Ok((addresses, port, host.to_owned()))
}

async fn read_some(stream: &mut Stream, into: &mut Vec<u8>) -> io::Result<usize> {
    let mut buf = vec![0u8; 4096];
    let n = std::future::poll_fn(|cx| {
        let mut chunk = ReadBuf::new(&mut buf);
        match Pin::new(&mut *stream).poll_read(cx, &mut chunk) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(chunk.filled().len())),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await?;
    into.extend_from_slice(&buf[..n]);
    Ok(n)
}

async fn write_all(stream: &mut Stream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let n = std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_write(cx, data)).await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
    }
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_flush(cx)).await
}

/// Diagnosis: opens a connection to the server through the environment's network, sends one `/ping` request or
/// none, and measures how long the server keeps the connection open after that.
async fn close_after(ctx: &Ctx, request: bool) -> Result<Duration> {
    let (addresses, port, host) = server_addresses(ctx).await?;
    let deadline = ctx.env.clock.now().saturating_add(Duration::from_secs(10));
    let mut opened = None;
    for ip in addresses {
        if let Ok(stream) = ctx
            .env
            .net
            .connect(SocketAddr::new(ip, port), deadline)
            .await
        {
            opened = Some(stream);
            break;
        }
    }
    let mut stream = opened.context("no address of the server accepted a connection")?;
    if request {
        let ping = format!("GET /ping HTTP/1.1\r\nHost: {host}\r\n\r\n");
        write_all(&mut stream, ping.as_bytes()).await?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"Ok.\n") {
            if read_some(&mut stream, &mut answer).await? == 0 {
                bail!(
                    "the server closed the connection before answering /ping: {:?}",
                    String::from_utf8_lossy(&answer)
                );
            }
        }
    }
    let start = ctx.env.clock.now();
    let mut rest = Vec::new();
    let eof = ctx
        .env
        .timeout(Duration::from_secs(120), async {
            loop {
                match read_some(&mut stream, &mut rest).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        })
        .await;
    if eof.is_err() {
        bail!("still open after 120 s");
    }
    Ok(ctx.env.clock.now().saturating_duration_since(start))
}

/// Diagnosis: the server's HTTP connection counters.
async fn server_counts(ctx: &Ctx) -> String {
    match ctx
        .admin_text(
            "SELECT event, toString(value) FROM system.events WHERE event LIKE 'HTTPServerConnections%' \
             UNION ALL SELECT metric, toString(value) FROM system.metrics WHERE metric = 'HTTPConnection' \
             ORDER BY 1",
        )
        .await
    {
        Ok(text) => text.trim().replace('\t', "=").replace('\n', ", "),
        Err(error) => format!("unread: {error:#}"),
    }
}

/// Diagnosis of the row below: repeated runs of its sequence and the server's timeouts measured on raw
/// connections.
async fn diagnose(ctx: &Ctx, idle: Duration, keep_alive: Duration) -> String {
    let receive = ctx
        .admin_text("SELECT value FROM system.settings WHERE name = 'http_receive_timeout'")
        .await
        .map_or_else(
            |error| format!("unread: {error:#}"),
            |v| v.trim().to_owned(),
        );
    let counts_before = server_counts(ctx).await;
    let samples = async {
        futures::join!(
            Box::pin(close_after(ctx, false)),
            Box::pin(close_after(ctx, true))
        )
    };
    let trials = async {
        let mut lines = String::new();
        let (mut paused, mut with_unused, mut failed) = (0, 0, 0);
        for n in 0..TRIALS {
            match trial(ctx, idle, keep_alive, &mut paused).await {
                Ok((line, unused, fails)) => {
                    with_unused += usize::from(unused > 0);
                    failed += usize::from(fails);
                    let _ = write!(lines, " t{n}: {line} |");
                }
                Err(error) => {
                    let _ = write!(lines, " t{n}: {error:#} |");
                }
            }
        }
        format!(
            "{TRIALS} trials, {with_unused} with a never-written connection at the pause, {failed} of {paused} \
             paused trials opened other than one connection:{lines}"
        )
    };
    let ((silent, pinged), trials) = futures::join!(Box::pin(samples), Box::pin(trials));
    let shown = |sample: Result<Duration>| match sample {
        Ok(d) => format!("{d:.3?}"),
        Err(error) => format!("failed: {error:#}"),
    };
    format!(
        "DIAGNOSIS http_receive_timeout {receive}; a raw connection with no request ended after {}, one after a \
         /ping answer ended after {}; server counters before: {counts_before}; after: {}; {trials}",
        shown(silent),
        shown(pinged),
        server_counts(ctx).await
    )
}

/// With the pool's idle timeout above the server's, as a `clickhouse.idle_timeout` set too high would make it,
/// a read after the server has closed the pooled connection still succeeds: it goes out on a new connection.
pub(crate) async fn above_server(ctx: &Ctx) -> Result<String> {
    let keep_alive = server_keep_alive(ctx).await?;
    let idle = keep_alive + Duration::from_secs(60);
    let diagnosis = Box::pin(diagnose(ctx, idle, keep_alive)).await;
    let (store, net) = counted_store(
        ctx,
        StoreConfig {
            idle_timeout: Some(idle),
            ..ctx.config.clone()
        },
    );
    store.detect().await.context("detect")?;
    expect(store.idle_timeout() == idle, || {
        format!(
            "detection replaced the configured idle timeout {idle:?} with {:?}",
            store.idle_timeout()
        )
    })?;
    read(&store).await?;
    let base = ctx.env.clock.now().nanos();
    let pause = keep_alive + Duration::from_secs(2);
    ctx.env.clock.sleep(pause).await;
    let before: Vec<u64> = net
        .conns()
        .iter()
        .map(|c| c.written.load(Ordering::Relaxed))
        .collect();
    let (start, counted) = (net.connects(), metric(ctx));
    let read2 = ctx.env.clock.now().nanos();
    let result = read(&store).await;
    let opened = net.connects() - start;
    let metered = metric(ctx) - counted;
    let row = format!(
        "ROW read 2 at {:+.3}s: {}",
        offset(read2, base),
        describe(&net.conns(), base, &before)
    );
    result.with_context(|| {
        format!("the read after the server closed the pooled connection [{row} {diagnosis}]")
    })?;
    expect(opened == 1, || {
        format!(
            "the read after a {pause:?} pause opened {opened} connections; the server should have closed the \
             pooled one after {keep_alive:?} [{row} {diagnosis}]"
        )
    })?;
    expect(metered == opened, || {
        format!(
            "crucible_clickhouse_connections_opened_total rose by {metered} while Net::connect opened {opened}"
        )
    })?;
    Ok(format!(
        "with the pool keeping idle connections for {idle:?} and the server for {keep_alive:?}, the read after a \
         {pause:?} pause succeeded on a new connection, which the metric counted [{row} {diagnosis}]"
    ))
}

/// Whether the host of an `http(s)://host:port` URL is an address rather than a name.
fn host_is_address(url: &str) -> bool {
    let authority = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = authority.split(['/', '?']).next().unwrap_or_default();
    host.starts_with('[')
        || host
            .rsplit_once(':')
            .map_or(host, |(host, _)| host)
            .parse::<IpAddr>()
            .is_ok()
}

/// A read whose connection could not be opened changed nothing, so it is sent once more, and only once, on the
/// short-read path and on the streaming path of typed plans. The failure is a name that does not resolve, so no
/// byte reaches the server; counted at `Net::resolve`, one resolution per attempt.
pub(crate) async fn resend(ctx: &Ctx) -> Result<String> {
    if host_is_address(&ctx.config.url) {
        return Ok(format!(
            "not run: {} names an address, so no name resolution can fail",
            ctx.config.url
        ));
    }
    let sql = statement("SELECT number FROM numbers(10)");
    for (failures, succeeds) in [(1, true), (2, false)] {
        let (store, net) = counted_store(ctx, ctx.config.clone());
        net.failing_resolves.store(failures, Ordering::Relaxed);
        let short = store.health().await;
        let (store, streaming_net) = counted_store(ctx, ctx.config.clone());
        streaming_net
            .failing_resolves
            .store(failures, Ordering::Relaxed);
        let streaming = store
            .raw_read(ServiceIdentity::Maint, &sql, Duration::from_secs(30), false)
            .map_err(|error| anyhow!("{error}"))?
            .drain()
            .await;
        for (path, attempts, ok, outcome) in [
            (
                "short read",
                net.resolves(),
                short == StoreHealth::Healthy,
                format!("{short:?}"),
            ),
            (
                "streaming read",
                streaming_net.resolves(),
                streaming.is_ok(),
                format!("{streaming:?}"),
            ),
        ] {
            expect(attempts == 2 && ok == succeeds, || {
                format!(
                    "a {path} whose first {failures} name resolutions fail made {attempts} attempts and ended \
                     {outcome}; expected 2 attempts and {}",
                    if succeeds { "success" } else { "failure" }
                )
            })?;
        }
    }
    Ok(
        "a short read and a streaming read whose first connection attempt fails are sent once more and succeed; \
         when the second attempt fails too they fail without a third"
            .to_owned(),
    )
}
