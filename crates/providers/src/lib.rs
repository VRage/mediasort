//! Metadata providers (online databases). Each provider implements a port of
//! `mediasort-application`; HTTP goes through the [`http::HttpClient`] port so tests never hit the network.

pub mod acoustid;
pub mod anilist;
pub mod cache;
pub mod http;
pub mod media_server;
pub mod musicbrainz;
pub mod omdb;
pub mod opensubtitles;
pub mod tmdb;
pub mod tmdb_meta;
pub mod tmdb_movie;
pub mod tvdb;

#[cfg(test)]
mod testing;
