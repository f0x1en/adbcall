//! JSON-RPC protocol between adbcalld and its clients: the envelope ([`rpc`]), method names
//! and parameters ([`methods`]), pushed events ([`events`]) and line framing ([`codec`]).

pub mod codec;
pub mod events;
pub mod methods;
pub mod rpc;
