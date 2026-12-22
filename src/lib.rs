//! On Air for Popamp: a broadcast plug-in that sends what plays to an
//! Icecast server as Ogg Opus. The calls are described in
//! [popamp-plugin-api](https://github.com/popamp/popamp-plugin-api).

pub mod icecast;
pub mod ogg;
pub mod opus;
pub mod resample;
pub mod settings;
pub mod station;

#[cfg(target_arch = "wasm32")]
mod plugin {
    use crate::station::{Link, Station};
    use extism_pdk::*;
    use popamp_plugin_api::{stream_write_bytes, Feed, Opened, Received, Sent, StreamOpen, TrackMeta, Version, VERSION};
    use std::cell::RefCell;

    #[host_fn]
    extern "ExtismHost" {
        fn popamp_stream_open(req: Json<StreamOpen>) -> Json<Opened>;
        fn popamp_stream_write(input: Vec<u8>) -> Json<Sent>;
        fn popamp_stream_read(handle: Json<u32>) -> Json<Received>;
        fn popamp_stream_close(handle: Json<u32>);
        fn popamp_off_air(why: String);
    }

    /// The player's connections, through its host functions.
    struct Host;

    impl Link for Host {
        fn open(&mut self, address: &str, tls: bool) -> Result<u32, String> {
            let Json(opened) =
                unsafe { popamp_stream_open(Json(StreamOpen { address: address.into(), tls })) }.map_err(|e| e.to_string())?;
            match opened.error {
                Some(why) => Err(why),
                None => Ok(opened.handle),
            }
        }

        fn write(&mut self, handle: u32, data: &[u8]) -> Result<usize, String> {
            let Json(sent) = unsafe { popamp_stream_write(stream_write_bytes(handle, data)) }.map_err(|e| e.to_string())?;
            match sent.error {
                Some(why) => Err(why),
                None => Ok(sent.taken as usize),
            }
        }

        fn read(&mut self, handle: u32) -> (Vec<u8>, Option<String>) {
            match unsafe { popamp_stream_read(Json(handle)) } {
                Ok(Json(r)) => (r.data, r.error),
                Err(e) => (Vec::new(), Some(e.to_string())),
            }
        }

        fn close(&mut self, handle: u32) {
            let _ = unsafe { popamp_stream_close(Json(handle)) };
        }
    }

    thread_local! {
        /// The station on air; the player calls one instance from one thread.
        static STATION: RefCell<Option<Station>> = const { RefCell::new(None) };
    }

    fn failed(e: String) -> WithReturnCode<Error> {
        WithReturnCode::new(Error::msg(e), 1)
    }

    /// Runs `f` on the station on air; when it ends the station, the
    /// player hears why and stops it. Not a failure: the plug-in stays on.
    fn on_air(f: impl FnOnce(&mut Station) -> Result<(), String>) -> FnResult<()> {
        let ended = STATION.with_borrow_mut(|s| s.as_mut().map(f));
        if let Some(Err(why)) = ended {
            STATION.take();
            unsafe { popamp_off_air(why)? };
        }
        Ok(())
    }

    #[plugin_fn]
    pub fn api_version(_: String) -> FnResult<Json<Version>> {
        Ok(Json(VERSION))
    }

    #[plugin_fn]
    pub fn start(_: Vec<u8>) -> FnResult<()> {
        let config = crate::settings::config(|key| config::get(key).ok().flatten()).map_err(failed)?;
        let station = Station::start(config, &mut Host).map_err(failed)?;
        if let Some(old) = STATION.replace(Some(station)) {
            old.stop(&mut Host);
        }
        Ok(())
    }

    #[plugin_fn]
    pub fn feed(input: Vec<u8>) -> FnResult<()> {
        let feed = Feed::from_bytes(&input).map_err(failed)?;
        on_air(|s| s.feed(&mut Host, feed.rate, &feed.music))
    }

    #[plugin_fn]
    pub fn track(Json(tags): Json<TrackMeta>) -> FnResult<()> {
        on_air(|s| s.track(&mut Host, &tags))
    }

    #[plugin_fn]
    pub fn stop(_: Vec<u8>) -> FnResult<()> {
        if let Some(station) = STATION.take() {
            station.stop(&mut Host);
        }
        Ok(())
    }
}
