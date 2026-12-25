use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, WIN32_ERROR,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE,
    REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::{AppError, AppResult};

pub struct RegistryKey {
    handle: HKEY,
    path: String,
}

impl RegistryKey {
    pub fn create_local_machine(path: &str, access: REG_SAM_FLAGS) -> AppResult<Self> {
        let mut handle = HKEY::default();
        let path_wide = to_wide(path);
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(path_wide.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                None,
                &raw mut handle,
                None,
            )
        };

        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "create",
                path: path.to_string(),
                code: result.0,
            });
        }

        Ok(Self {
            handle,
            path: path.to_string(),
        })
    }

    pub fn open_local_machine(path: &str, access: REG_SAM_FLAGS) -> AppResult<Self> {
        let mut handle = HKEY::default();
        let path_wide = to_wide(path);
        let result = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(path_wide.as_ptr()),
                Some(0),
                access,
                &raw mut handle,
            )
        };

        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "open",
                path: path.to_string(),
                code: result.0,
            });
        }

        Ok(Self {
            handle,
            path: path.to_string(),
        })
    }

    pub fn delete_tree_local_machine(path: &str) -> AppResult<()> {
        let path_wide = to_wide(path);
        let result =
            unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR::from_raw(path_wide.as_ptr())) };

        if result != WIN32_ERROR(0) && result != ERROR_FILE_NOT_FOUND {
            return Err(AppError::Registry {
                operation: "delete",
                path: path.to_string(),
                code: result.0,
            });
        }

        Ok(())
    }

    pub fn set_string(&self, name: &str, value: &str) -> AppResult<()> {
        let name_wide = to_wide(name);
        let value_wide = to_wide(value);
        let bytes = unsafe {
            std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2)
        };
        let result = unsafe {
            RegSetValueExW(
                self.handle,
                PCWSTR::from_raw(name_wide.as_ptr()),
                Some(0),
                REG_SZ,
                Some(bytes),
            )
        };

        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "set string",
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }

        Ok(())
    }

    pub fn set_dword(&self, name: &str, value: u32) -> AppResult<()> {
        let name_wide = to_wide(name);
        let bytes = value.to_ne_bytes();
        let result = unsafe {
            RegSetValueExW(
                self.handle,
                PCWSTR::from_raw(name_wide.as_ptr()),
                Some(0),
                REG_DWORD,
                Some(&bytes),
            )
        };

        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "set dword",
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }

        Ok(())
    }

    pub fn set_multi_string(&self, name: &str, values: &[String]) -> AppResult<()> {
        let name_wide = to_wide(name);
        let value_wide = encode_multi_sz(values);
        let bytes = unsafe {
            std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2)
        };
        let result = unsafe {
            RegSetValueExW(
                self.handle,
                PCWSTR::from_raw(name_wide.as_ptr()),
                Some(0),
                REG_MULTI_SZ,
                Some(bytes),
            )
        };

        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "set multi string",
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }

        Ok(())
    }

    pub fn delete_value(&self, name: &str) -> AppResult<()> {
        let name_wide = to_wide(name);
        let result = unsafe { RegDeleteValueW(self.handle, PCWSTR::from_raw(name_wide.as_ptr())) };

        if result != WIN32_ERROR(0) && result != ERROR_FILE_NOT_FOUND {
            return Err(AppError::Registry {
                operation: "delete value",
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }

        Ok(())
    }

    pub fn get_string(&self, name: &str) -> AppResult<Option<String>> {
        let Some((reg_type, wide)) = self.get_wide_value(name, "get string")? else {
            return Ok(None);
        };

        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            return Err(AppError::RegistryTypeMismatch {
                path: format!("{}\\{}", self.path, name),
                expected: "REG_SZ or REG_EXPAND_SZ",
                actual: reg_type.0,
            });
        }

        let mut text = String::from_utf16_lossy(&wide);
        while text.ends_with('\0') {
            text.pop();
        }

        if reg_type == REG_EXPAND_SZ {
            Ok(Some(expand_environment_strings(&text)))
        } else {
            Ok(Some(text))
        }
    }

    pub fn get_multi_string(&self, name: &str) -> AppResult<Option<Vec<String>>> {
        let Some((reg_type, wide)) = self.get_wide_value(name, "get multi string")? else {
            return Ok(None);
        };

        if reg_type != REG_MULTI_SZ {
            return Err(AppError::RegistryTypeMismatch {
                path: format!("{}\\{}", self.path, name),
                expected: "REG_MULTI_SZ",
                actual: reg_type.0,
            });
        }

        Ok(Some(decode_multi_sz(&wide)))
    }

    /// Reads a registry value directly into a properly 2-byte-aligned `Vec<u16>`,
    /// returning both its `REG_VALUE_TYPE` and the `u16` code units.
    fn get_wide_value(
        &self,
        name: &str,
        operation: &'static str,
    ) -> AppResult<Option<(REG_VALUE_TYPE, Vec<u16>)>> {
        let name_wide = to_wide(name);
        let mut size = 0u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let probe = unsafe {
            RegQueryValueExW(
                self.handle,
                PCWSTR::from_raw(name_wide.as_ptr()),
                None,
                Some(&raw mut reg_type),
                None,
                Some(&raw mut size),
            )
        };

        if probe == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if probe != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation,
                path: format!("{}\\{}", self.path, name),
                code: probe.0,
            });
        }

        // The value can grow between the size probe and the read; on
        // ERROR_MORE_DATA `size` holds the new byte requirement, so retry.
        loop {
            let word_capacity = (size as usize).div_ceil(2).max(1);
            let mut buffer = vec![0u16; word_capacity];
            let mut read_bytes = (word_capacity * 2) as u32;
            let result = unsafe {
                RegQueryValueExW(
                    self.handle,
                    PCWSTR::from_raw(name_wide.as_ptr()),
                    None,
                    Some(&raw mut reg_type),
                    Some(buffer.as_mut_ptr().cast::<u8>()),
                    Some(&raw mut read_bytes),
                )
            };

            if result == WIN32_ERROR(0) {
                buffer.truncate((read_bytes as usize) / 2);
                return Ok(Some((reg_type, buffer)));
            }
            if result == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if result == ERROR_MORE_DATA {
                size = read_bytes;
                continue;
            }
            return Err(AppError::Registry {
                operation,
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }
    }

    pub fn get_dword(&self, name: &str) -> AppResult<Option<u32>> {
        let name_wide = to_wide(name);
        let mut value = 0u32;
        let mut size = 4u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let result = unsafe {
            RegQueryValueExW(
                self.handle,
                PCWSTR::from_raw(name_wide.as_ptr()),
                None,
                Some(&raw mut reg_type),
                Some((&raw mut value).cast::<u8>()),
                Some(&raw mut size),
            )
        };

        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if result == ERROR_MORE_DATA || (result == WIN32_ERROR(0) && reg_type != REG_DWORD) {
            return Err(AppError::RegistryTypeMismatch {
                path: format!("{}\\{}", self.path, name),
                expected: "REG_DWORD",
                actual: reg_type.0,
            });
        }
        if result != WIN32_ERROR(0) {
            return Err(AppError::Registry {
                operation: "get dword",
                path: format!("{}\\{}", self.path, name),
                code: result.0,
            });
        }
        if size != 4 {
            return Err(AppError::RegistryTypeMismatch {
                path: format!("{}\\{}", self.path, name),
                expected: "4-byte REG_DWORD",
                actual: reg_type.0,
            });
        }

        Ok(Some(value))
    }

    pub fn enum_subkeys(&self) -> AppResult<Vec<String>> {
        let mut names = Vec::new();
        let mut index = 0u32;

        loop {
            let mut name_len = 256u32;
            let mut name = vec![0u16; name_len as usize];
            let result = unsafe {
                RegEnumKeyExW(
                    self.handle,
                    index,
                    Some(PWSTR::from_raw(name.as_mut_ptr())),
                    &raw mut name_len,
                    None,
                    Some(PWSTR::null()),
                    None,
                    None,
                )
            };

            if result == ERROR_FILE_NOT_FOUND || result == ERROR_NO_MORE_ITEMS {
                break;
            }
            if result != WIN32_ERROR(0) {
                return Err(AppError::Registry {
                    operation: "enum subkeys",
                    path: self.path.clone(),
                    code: result.0,
                });
            }

            names.push(String::from_utf16_lossy(&name[..name_len as usize]));
            index += 1;
        }

        Ok(names)
    }
}

impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.handle);
        }
    }
}

#[must_use]
pub fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encode strings as a `REG_MULTI_SZ` blob: each string null-terminated,
/// with a final extra null. An empty list encodes as two nulls.
#[must_use]
pub fn encode_multi_sz(values: &[String]) -> Vec<u16> {
    let mut wide = Vec::new();
    for value in values {
        wide.extend(value.encode_utf16());
        wide.push(0);
    }
    wide.push(0);
    if values.is_empty() {
        wide.push(0);
    }
    wide
}

#[must_use]
pub fn decode_multi_sz(wide: &[u16]) -> Vec<String> {
    wide.split(|&ch| ch == 0)
        .filter(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn expand_environment_strings(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let input_wide = to_wide(input);
    let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR::from_raw(input_wide.as_ptr()), None) };
    if needed == 0 {
        return input.to_string();
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe {
        ExpandEnvironmentStringsW(PCWSTR::from_raw(input_wide.as_ptr()), Some(&mut buffer))
    };
    if written == 0 || written > needed {
        return input.to_string();
    }
    String::from_utf16_lossy(&buffer[..(written as usize).saturating_sub(1)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_sz_round_trip() {
        let values = vec!["KEY=value".to_string(), "PATH=C:\\a b".to_string()];
        let encoded = encode_multi_sz(&values);
        assert_eq!(encoded.last(), Some(&0));
        assert_eq!(decode_multi_sz(&encoded), values);
    }

    #[test]
    fn multi_sz_empty_list() {
        let encoded = encode_multi_sz(&[]);
        assert_eq!(encoded, vec![0, 0]);
        assert!(decode_multi_sz(&encoded).is_empty());
    }

    #[test]
    fn expand_environment_strings_expands_known_var() {
        // SystemRoot or ComSpec is always defined on Windows.
        let expanded = expand_environment_strings(r"%SystemRoot%\System32");
        assert!(!expanded.contains("%SystemRoot%"));
        assert!(expanded.ends_with(r"\System32"));
    }
}
