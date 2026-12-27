//! 数据源：只有 BLE 直连一路。
//!
//! 以前还有「扫 Garmin Express 缓存」「扫 U 盘挂载点」两个来源，现在都去掉了：
//! 数据一律从手表本身取，避免和 Garmin Express 的缓存格式耦合。

pub mod ble;
