extern crate alloc;

pub(crate) use alloc::sync::Arc;
pub(crate) use core::net::{IpAddr, SocketAddr};
pub(crate) use core::str::FromStr;
pub(crate) use core::time::Duration;
#[cfg(unix)]
pub(crate) use std::os::unix::process::CommandExt;
pub(crate) use std::{
    collections::HashMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) use crate::config::config;
pub(crate) use reqwest::redirect::Policy;
pub(crate) use serde_json::Value;
pub(crate) use sqlx::{SqlitePool, sqlite::SqliteConnectOptions, sqlite::SqlitePoolOptions};
pub(crate) use teloxide::{
    prelude::*,
    types::{
        ChatId, FileId, InputFile, InputMedia, InputMediaAudio, InputMediaDocument,
        InputMediaPhoto, InputMediaVideo, Message, MessageId, ParseMode, ReactionType,
        ReplyParameters, UserId,
    },
};
pub(crate) use tokio::{
    io::AsyncReadExt,
    net::lookup_host,
    process::Command,
    sync::{RwLock, Semaphore},
    time,
};
pub(crate) use url::Url;
