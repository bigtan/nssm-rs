use std::fmt::{self, Display, Formatter};

use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_ACCESS_DENIED};

#[derive(Debug)]
pub enum AppError {
    Io(std::io::Error),
    Windows(windows::core::Error),
    WindowsService(windows_service::Error),
    Registry {
        operation: &'static str,
        path: String,
        code: u32,
    },
    RegistryTypeMismatch {
        path: String,
        expected: &'static str,
        actual: u32,
    },
    InvalidServiceName(String),
    InvalidParameterValue {
        parameter: String,
        value: String,
    },
    UnknownParameter(String),
    InvalidServiceState(u32),
    Message(String),
}

pub type AppResult<T> = Result<T, AppError>;

const ADMIN_HINT: &str = " (access denied; please run as Administrator)";

impl Display for AppError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => {
                write!(f, "{error}")?;
                if error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                    f.write_str(ADMIN_HINT)?;
                }
                Ok(())
            }
            Self::Windows(error) => {
                write!(f, "{error}")?;
                if error.code() == E_ACCESSDENIED
                    || error.code() == ERROR_ACCESS_DENIED.to_hresult()
                {
                    f.write_str(ADMIN_HINT)?;
                }
                Ok(())
            }
            Self::WindowsService(error) => {
                write!(f, "{error}")?;
                if matches!(
                    error,
                    windows_service::Error::Winapi(io_err)
                        if io_err.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32)
                ) {
                    f.write_str(ADMIN_HINT)?;
                }
                Ok(())
            }
            Self::Registry {
                operation,
                path,
                code,
            } => {
                write!(f, "Registry {operation} failed for '{path}' (code {code})")?;
                if *code == ERROR_ACCESS_DENIED.0 {
                    f.write_str(ADMIN_HINT)?;
                }
                Ok(())
            }
            Self::RegistryTypeMismatch {
                path,
                expected,
                actual,
            } => write!(
                f,
                "Registry value '{path}' has unexpected type {actual} (expected {expected})"
            ),
            Self::InvalidServiceName(name) => {
                write!(f, "Invalid Windows service name: '{name}'")
            }
            Self::InvalidParameterValue { parameter, value } => {
                write!(f, "Invalid value '{value}' for parameter '{parameter}'")
            }
            Self::UnknownParameter(parameter) => write!(f, "Unknown parameter: {parameter}"),
            Self::InvalidServiceState(state) => {
                write!(f, "Invalid Windows service state: {state}")
            }
            Self::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Windows(error) => Some(error),
            Self::WindowsService(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<windows::core::Error> for AppError {
    fn from(value: windows::core::Error) -> Self {
        Self::Windows(value)
    }
}

impl From<windows_service::Error> for AppError {
    fn from(value: windows_service::Error) -> Self {
        Self::WindowsService(value)
    }
}

impl From<std::num::ParseIntError> for AppError {
    fn from(value: std::num::ParseIntError) -> Self {
        Self::Message(value.to_string())
    }
}

impl From<ctrlc::Error> for AppError {
    fn from(value: ctrlc::Error) -> Self {
        Self::Message(value.to_string())
    }
}
