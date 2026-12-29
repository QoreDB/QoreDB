// SPDX-License-Identifier: Apache-2.0

//! The connection to the server. Tiberius neither stops a request nor survives
//! some types: this wrapper knows when a connection can no longer be used.

use std::borrow::Cow;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;

use bb8::ManageConnection;
use bb8_tiberius::ConnectionManager;
use tiberius::error::{Error, IoErrorKind};
use tiberius::{Client, QueryStream, Row, ToSql};
use tokio::net::TcpStream;
use tokio_util::compat::Compat;

type Result<T> = std::result::Result<T, Error>;

const UNREADABLE: &str = "a column has a type that cannot be read (sql_variant, hierarchyid, \
     geography, geometry, or one of your own): convert it, for example with \
     CAST(column AS NVARCHAR(MAX))";

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Answering,
    Lost,
}

pub struct MssqlClient {
    client: Option<Client<Compat<TcpStream>>>,
    state: State,
}

impl MssqlClient {
    pub async fn simple_query<'a, 'b>(
        &'a mut self,
        sql: impl Into<Cow<'b, str>>,
    ) -> Result<Answer<'a>>
    where
        'a: 'b,
    {
        let (client, state) = self.start()?;
        let stream = guarded(state, client.simple_query(sql)).await?;
        Ok(Answer { stream, state })
    }

    pub async fn query<'a, 'b>(
        &'a mut self,
        sql: impl Into<Cow<'b, str>>,
        params: &'b [&'b dyn ToSql],
    ) -> Result<Answer<'a>>
    where
        'a: 'b,
    {
        let (client, state) = self.start()?;
        let stream = guarded(state, client.query(sql, params)).await?;
        Ok(Answer { stream, state })
    }

    fn start(&mut self) -> Result<(&mut Client<Compat<TcpStream>>, &mut State)> {
        if self.state != State::Ready {
            self.close();
        }
        let client = self.client.as_mut().ok_or_else(|| Error::Io {
            kind: IoErrorKind::NotConnected,
            message: "this connection was closed, and its transaction rolled back".to_string(),
        })?;
        self.state = State::Answering;
        Ok((client, &mut self.state))
    }

    /// A request was dropped before the end of its answer, or misread.
    pub fn is_unusable(&self) -> bool {
        self.state != State::Ready
    }

    /// The server stops what it runs for a connection that closes, and rolls its
    /// transaction back.
    pub fn close(&mut self) {
        self.client = None;
        self.state = State::Lost;
    }
}

pub struct Answer<'a> {
    stream: QueryStream<'a>,
    state: &'a mut State,
}

impl Answer<'_> {
    pub async fn into_results(self) -> Result<Vec<Vec<Row>>> {
        let results = guarded(self.state, self.stream.into_results()).await?;
        *self.state = State::Ready;
        Ok(results)
    }

    pub async fn into_first_result(self) -> Result<Vec<Row>> {
        let results = self.into_results().await?;
        Ok(results.into_iter().next().unwrap_or_default())
    }
}

/// Tiberius panics on the types it does not know, and an unread answer would be
/// taken for the one of the next request.
async fn guarded<T>(state: &mut State, request: impl Future<Output = Result<T>>) -> Result<T> {
    let mut request = pin!(request);
    let result = std::future::poll_fn(|context| {
        match catch_unwind(AssertUnwindSafe(|| request.as_mut().poll(context))) {
            Ok(poll) => poll,
            Err(_) => Poll::Ready(Err(Error::Conversion(UNREADABLE.into()))),
        }
    })
    .await;
    match &result {
        Ok(_) => {}
        // The connection goes on after an error of the statement.
        Err(Error::Server(_)) => *state = State::Ready,
        Err(_) => *state = State::Lost,
    }
    result
}

pub struct MssqlConnections(ConnectionManager);

impl MssqlConnections {
    pub fn new(config: tiberius::Config) -> Self {
        Self(ConnectionManager::new(config))
    }
}

impl ManageConnection for MssqlConnections {
    type Connection = MssqlClient;
    type Error = bb8_tiberius::Error;

    async fn connect(&self) -> std::result::Result<MssqlClient, Self::Error> {
        Ok(MssqlClient {
            client: Some(self.0.connect().await?),
            state: State::Ready,
        })
    }

    async fn is_valid(&self, conn: &mut MssqlClient) -> std::result::Result<(), Self::Error> {
        conn.simple_query("SELECT 1").await?.into_results().await?;
        Ok(())
    }

    fn has_broken(&self, conn: &mut MssqlClient) -> bool {
        conn.is_unusable()
    }
}
