//! 日志级别：日志抽屉给每条记录染色、加徽标。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warn,
    Error,
}
