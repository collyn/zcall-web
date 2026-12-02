//! zcall-web: media bridge for Zalo 1-1 and group calls made from chat.zalo.me.
//!
//! The browser extension does the signalling (Zalo's voicecall HTTP API and the
//! `voip` control events), the audio (getUserMedia + WebCodecs Opus) and the video
//! (WebCodecs H.264); this binary, started by the browser as a Native Messaging
//! host, does what a browser cannot: UDP to Zalo's relays, their packet framing,
//! SRTP and the RTCP feedback.

pub mod group;
pub mod host;
pub mod install;
pub mod rtcp;
pub mod rtp;
pub mod session;
pub mod srtp;
pub mod store;
pub mod video;
pub mod zrtp;
