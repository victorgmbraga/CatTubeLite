//! CatTube's logic, independent of the window: YouTube's TV interface, the
//! screens' state, the player (mpv) and the on-screen keyboard. Everything
//! here is unit-tested without a display or a network.

pub mod community;
pub mod env;
pub mod error;
pub mod home_cache;
pub mod input;
pub mod library;
pub mod mpv;
pub mod osk;
pub mod player;
pub mod process;
pub mod scan;
pub mod stream;
pub mod tube;
pub mod util;
pub mod watched;
pub mod youtube;

pub use error::{Error, Result};
