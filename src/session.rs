//! The Telegram session, kept in a small file locked with this Windows account's key: whoever has
//! what's in it is signed in as the user. (grammers' own SQLite session bundles a second copy of
//! SQLite, which clashes with the library's, and isn't locked.)
use crate::addons;
use grammers_session::types::{ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session, SessionData};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    home_dc: i32,
    dcs: Vec<DcOption>,
    peers: Vec<PeerInfo>,
}

impl FileSession {
    pub fn open(path: PathBuf) -> Self {
        // In the first trials it was the same JSON, unlocked.
        let old = path.with_extension("json");
        if let Ok(plain) = std::fs::read(&old) {
            let kept =
                path.exists() || serde_json::from_slice::<Saved>(&plain).is_err() || write(&path, &plain).is_ok();
            if kept {
                _ = std::fs::remove_file(old);
            }
        }
        let mut data = SessionData::default();
        let saved = std::fs::read(&path).ok().and_then(|b| addons::unlock(&b).ok());
        if let Some(saved) = saved.and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) {
            data.home_dc = saved.home_dc;
            data.dc_options.extend(saved.dcs.into_iter().map(|d| (d.id, d)));
            data.peer_infos = saved.peers.into_iter().map(|p| (p.id(), p)).collect();
        }
        Self { path, data: Mutex::new(data) }
    }

    fn change(&self, f: impl FnOnce(&mut SessionData) -> bool) -> io::Result<()> {
        let mut data = self.data.lock().unwrap();
        if !f(&mut data) {
            return Ok(());
        }
        let saved = Saved {
            home_dc: data.home_dc,
            dcs: data.dc_options.values().cloned().collect(),
            peers: data.peer_infos.values().cloned().collect(),
        };
        write(&self.path, &serde_json::to_vec(&saved)?)
    }
}

/// Locks the session. Written beside the file and swapped in, so a crash midway can't lose the login.
fn write(path: &Path, plain: &[u8]) -> io::Result<()> {
    let part = path.with_extension("tmp");
    std::fs::write(&part, addons::lock(plain).map_err(io::Error::other)?)?;
    std::fs::rename(&part, path)
}

fn merge(data: &mut SessionData, peer: PeerInfo) -> bool {
    match data.peer_infos.get_mut(&peer.id()) {
        Some(known) => {
            let before = known.clone();
            known.extend_info(&peer);
            *known != before
        }
        None => {
            data.peer_infos.insert(peer.id(), peer);
            true
        }
    }
}

impl Session for FileSession {
    type Error = io::Error;

    fn home_dc_id(&self) -> io::Result<i32> {
        Ok(self.data.lock().unwrap().home_dc)
    }
    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.change(|d| {
                d.home_dc = dc_id;
                true
            })
        })
    }
    fn dc_option(&self, dc_id: i32) -> io::Result<Option<DcOption>> {
        Ok(self.data.lock().unwrap().dc_options.get(&dc_id).cloned())
    }
    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, io::Result<()>> {
        let dc = dc_option.clone();
        Box::pin(async move { self.change(|d| d.dc_options.insert(dc.id, dc.clone()) != Some(dc)) })
    }
    fn peer(&self, peer: PeerId) -> BoxFuture<'_, io::Result<Option<PeerInfo>>> {
        Box::pin(async move { Ok(self.data.lock().unwrap().peer_infos.get(&peer).cloned()) })
    }
    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move { self.change(|d| merge(d, peer)) })
    }
    fn cache_peers(&self, peers: Vec<PeerInfo>) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move { self.change(|d| peers.into_iter().fold(false, |changed, p| merge(d, p) | changed)) })
    }
    // Updates aren't used, so their state lives only as long as the app runs.
    fn updates_state(&self) -> BoxFuture<'_, io::Result<UpdatesState>> {
        Box::pin(async move { Ok(self.data.lock().unwrap().updates_state.clone()) })
    }
    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            let state = &mut self.data.lock().unwrap().updates_state;
            match update {
                UpdateState::All(all) => *state = all,
                UpdateState::Primary { pts, date, seq } => (state.pts, state.date, state.seq) = (pts, date, seq),
                UpdateState::Secondary { qts } => state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    state.channels.retain(|c| c.id != id);
                    state.channels.push(ChannelState { id, pts });
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn login_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("telemusic-test-{}.bin", std::process::id()));
        let s = FileSession::open(path.clone());
        s.set_home_dc_id(4).await.unwrap();
        let mut dc = s.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([7; 256]);
        s.set_dc_option(&dc).await.unwrap();
        let again = FileSession::open(path.clone());
        assert_eq!(again.home_dc_id().unwrap(), 4);
        assert_eq!(again.dc_option(4).unwrap().unwrap().auth_key, Some([7; 256]));
        // Nothing in the file can be read, and one from before that was is taken over and gone.
        let locked = std::fs::read(&path).unwrap();
        assert!(!locked.windows(7).any(|w| w == b"home_dc"));
        let old = path.with_extension("json");
        std::fs::write(&old, addons::unlock(&locked).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(FileSession::open(path.clone()).dc_option(4).unwrap().unwrap().auth_key, Some([7; 256]));
        assert!(path.exists() && !old.exists());
        std::fs::remove_file(path).unwrap();
    }
}
