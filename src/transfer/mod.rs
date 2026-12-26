//! 已配对机器之间的点对点加密文件传输（复用 Tailscale / 局域网地址与 TLS 1.3 身份）。
//!
//! 传输协议复用后台服务控制端口（TCP 7432），支持多文件、整个文件夹（含空目录）以及
//! 基于前缀 SHA-256 校验的断点续传，接收端自动保存到指定目录。

pub mod client;
pub mod protocol;
pub mod server;
pub mod store;

pub use client::{send, SendEvent, SendOptions};
pub use protocol::HANDSHAKE_LINE;
pub use server::handle_session;
pub use store::{
    default_receive_dir, set_config, Direction, EffectiveConfig, TransferConfig, TransferList,
    TransferRecord, TransferStatus, TransferStore,
};
