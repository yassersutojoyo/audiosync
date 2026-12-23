//! Whose rights the account's files are touched with. The uninstaller's restore
//! may run as administrator, but those files are the account's own, so it reads
//! and writes them with the account's ordinary rights (S474).

use windows::Win32::Foundation::HANDLE;
use windows::core::{Owned, Result};

#[derive(Clone, Copy)]
pub struct Rights(Option<fn() -> Result<Owned<HANDLE>>>);

impl Rights {
    /// This process's own.
    pub const OWN: Rights = Rights(None);
    /// The account's, without an administrator's.
    pub const ORDINARY: Rights = Rights(Some(|| Err(windows::Win32::Foundation::E_NOTIMPL.into())));
    /// Rights Windows doesn't give.
    #[cfg(test)]
    pub const REFUSED: Rights = Rights(Some(|| {
        Err(windows::Win32::Foundation::E_ACCESSDENIED.into())
    }));

    /// Without these rights `read` still runs, with this process's own: a
    /// record that isn't read would leave the outputs where they are.
    pub fn read<T>(self, mut read: impl FnMut() -> T) -> T {
        self.run(&mut read).unwrap_or_else(|_| read())
    }

    /// Without these rights `write` doesn't run.
    pub fn write(
        self,
        write: impl FnOnce() -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        self.run(write)
            .unwrap_or_else(|error| Err(format!("the account's rights: {error}")))
    }

    fn run<T>(self, work: impl FnOnce() -> T) -> Result<T> {
        Ok(work())
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of_val;

    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, PSID, TOKEN_QUERY, TokenOwner, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    use windows::Win32::UI::Shell::IsUserAnAdmin;

    use super::*;

    /// This thread's own token, while it has one.
    fn thread_token() -> Option<Owned<HANDLE>> {
        let mut token = HANDLE::default();
        // SAFETY: `token` outlives the call and is owned once it is open.
        unsafe {
            OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token).ok()?;
            Some(Owned::new(token))
        }
    }

    /// Whether this thread has the account's rights: no administrator's, and
    /// what it makes belongs to the account.
    fn ordinary_now() -> bool {
        let Some(token) = thread_token() else {
            return false;
        };
        let (mut user, mut owner) = ([0usize; 16], [0usize; 16]);
        let mut length = 0;
        // SAFETY: each buffer has the size passed along and outlives the
        // calls; both structures start with the pointer to their SID.
        unsafe {
            for (class, buffer) in [(TokenUser, &mut user), (TokenOwner, &mut owner)] {
                let size = size_of_val(buffer) as u32;
                let to = Some(buffer.as_mut_ptr().cast());
                GetTokenInformation(*token, class, to, size, &mut length).expect("the token");
            }
            let sid = |buffer: &[usize; 16]| PSID(buffer[0] as *mut _);
            !IsUserAnAdmin().as_bool() && EqualSid(sid(&user), sid(&owner)).is_ok()
        }
    }

    // covers: S474
    #[test]
    fn the_accounts_rights_end_with_the_work_however_it_ends() {
        let mut seen = Vec::new();
        let written = Rights::ORDINARY.write(|| {
            seen.push(ordinary_now());
            Ok(())
        });
        assert_eq!(written, Ok(()));
        assert!(thread_token().is_none(), "after a write");
        let failed = Rights::ORDINARY.write(|| {
            seen.push(ordinary_now());
            Err("the disk is full".to_owned())
        });
        assert_eq!(failed, Err("the disk is full".to_owned()));
        assert!(thread_token().is_none(), "after an error");
        let panicked = std::panic::catch_unwind(|| {
            Rights::ORDINARY.read(|| {
                assert!(!ordinary_now(), "a read that panics");
            })
        });
        assert!(panicked.is_err());
        assert!(thread_token().is_none(), "after a panic");
        assert_eq!(seen, [true, true]);
    }
}
