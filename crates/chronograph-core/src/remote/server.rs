//! The server: a repository for clients on other machines.

mod connections;
mod http;
mod options;
mod protocol;

pub use connections::RepositoryServer;
#[cfg(test)]
pub(super) use http::Reply;
pub use options::ServerOptions;
#[cfg(test)]
pub(super) use options::{CHECKS_KEPT, MAX_KEPT, credential, same_secret};
