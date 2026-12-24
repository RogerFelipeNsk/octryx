//! Marca de confinamento do kernel de um processo (D52).
//!
//! A marca é herdada pelos filhos e não se perde com `setsid` nem duplo fork, ao contrário da
//! árvore de processos. `true` significa "confinado ou não verificável": falha fechada.

/// Diz se o processo `pid` está sob um sandbox do SO.
///
/// - macOS: `sandbox_check(pid, NULL, 0)` diferente de 0 (pid morto também devolve 1).
/// - Linux: `NoNewPrivs: 1` em `/proc/<pid>/status` (o lançador Landlock liga a marca);
///   arquivo ausente ou ilegível conta como confinado.
/// - Outros SOs: sem marca, devolve `false`.
#[must_use]
pub fn is_confined(pid: u32) -> bool {
    imp::is_confined(pid)
}

#[cfg(target_os = "macos")]
mod imp {
    #[allow(unsafe_code)]
    mod ffi {
        use std::ffi::{c_char, c_int};

        unsafe extern "C" {
            fn sandbox_check(pid: c_int, operation: *const c_char, type_: c_int) -> c_int;
        }

        /// Único ponto de FFI do workspace.
        pub fn check(pid: c_int) -> c_int {
            // SAFETY: `sandbox_check` da libSystem só lê os argumentos por valor; `operation`
            // NULL com `type_` 0 é a forma documentada de perguntar "este pid está confinado?"
            // e nenhum ponteiro é retido depois da chamada.
            unsafe { sandbox_check(pid, std::ptr::null(), 0) }
        }
    }

    pub fn is_confined(pid: u32) -> bool {
        match i32::try_from(pid) {
            Ok(raw) => ffi::check(raw) != 0,
            Err(_) => true,
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub fn is_confined(pid: u32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/status")) {
            Ok(text) => no_new_privs(&text),
            Err(_) => true,
        }
    }

    /// `NoNewPrivs:` ausente na saída também conta como confinado.
    pub(super) fn no_new_privs(status: &str) -> bool {
        status
            .lines()
            .find_map(|l| l.strip_prefix("NoNewPrivs:"))
            .is_none_or(|v| v.trim() != "0")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn interpreta_nonewprivs() {
            assert!(!no_new_privs("Name:\tx\nNoNewPrivs:\t0\nSeccomp:\t0\n"));
            assert!(no_new_privs("Name:\tx\nNoNewPrivs:\t1\n"));
            assert!(no_new_privs("Name:\tx\n"));
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    pub fn is_confined(_pid: u32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_inexistente_conta_como_confinado() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(is_confined(u32::MAX - 1));
    }
}
