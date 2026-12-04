//! Metadata providers (online databases). Each provider implements a port of
//! `mediasort-application`; HTTP goes through the [`http::HttpClient`] port so tests never hit the network.

pub mod http;
pub mod tmdb;
