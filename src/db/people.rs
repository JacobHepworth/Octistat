//! People and the media server accounts they sign in with.
//!
//! Combining accounts decides whose history is shown together. Whether an account may sign in is
//! separate, so turning one off never changes the history.

use anyhow::{Result, bail};
use rusqlite::{Connection, params};

use crate::db::{Database, parse_dt_opt};
use crate::models::{Person, SignInAccount};

/// Accounts a connected server can verify. Imported and manual profiles cannot sign in.
const CAN_SIGN_IN: &str = "is_current_server_user = 1 AND server_id != 'local' AND origin IN ('jellyfin', 'ferrofin', 'plex')";

impl Database {
    /// Everyone with a current profile, by name, with their accounts. The main account comes first.
    pub fn list_people(&self) -> Result<Vec<Person>> {
        self.with_conn(|conn| {
            let mut people = Vec::new();
            let mut stmt = conn.prepare(&format!(
                "SELECT user_id, COALESCE(NULLIF(friendly_name, ''), username) AS name FROM users u
                 WHERE merged_into IS NULL AND (is_current_server_user = 1 OR EXISTS (
                     SELECT 1 FROM (SELECT merged_into AS root FROM users WHERE {CAN_SIGN_IN}) a WHERE a.root = u.user_id))
                 ORDER BY LOWER(name), user_id"
            ))?;
            for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (user_id, name) = row?;
                people.push(Person { user_id, name, accounts: Vec::new(), imported_accounts: 0 });
            }
            let index: std::collections::HashMap<String, usize> = people
                .iter()
                .enumerate()
                .map(|(i, p)| (p.user_id.clone(), i))
                .collect();

            let mut stmt = conn.prepare(&format!(
                "SELECT u.user_id, u.username, u.origin, u.is_admin, u.sign_in_allowed, u.last_seen_at,
                        COALESCE(u.merged_into, u.user_id), ms.name, COALESCE(p.plays, 0),
                        u.user_id IN (SELECT user_id FROM users WHERE {CAN_SIGN_IN})
                 FROM users u
                 LEFT JOIN media_servers ms ON ms.id = u.server_id
                 LEFT JOIN (SELECT raw_user_id, COUNT(*) AS plays FROM playback_sessions GROUP BY raw_user_id) p
                        ON p.raw_user_id = u.user_id
                 ORDER BY u.merged_into IS NOT NULL, u.origin = 'plex', LOWER(u.username)"
            ))?;
            let rows = stmt.query_map([], |r| {
                let seen: Option<String> = r.get(5)?;
                Ok((
                    r.get::<_, String>(6)?,
                    r.get::<_, bool>(9)?,
                    SignInAccount {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        is_plex: r.get::<_, String>(2)? == "plex",
                        is_admin: r.get(3)?,
                        sign_in_allowed: r.get(4)?,
                        last_seen_at: seen.as_deref().and_then(parse_dt_opt),
                        server_name: r.get(7)?,
                        plays: r.get(8)?,
                    },
                ))
            })?;
            for row in rows {
                let (root, can_sign_in, account) = row?;
                let Some(person) = index.get(&root).map(|i| &mut people[*i]) else { continue };
                if can_sign_in {
                    person.accounts.push(account);
                } else if account.user_id != root {
                    person.imported_accounts += 1;
                }
            }
            Ok(people)
        })
    }

    /// Whether an account may sign in. Accounts that never signed in before may.
    pub fn sign_in_allowed(&self, user_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COALESCE((SELECT sign_in_allowed FROM users WHERE user_id = ?1), 1)",
                params![user_id],
                |r| r.get(0),
            )?)
        })
    }

    /// Turns signing in with an account on or off. Turning it off ends its open sessions.
    pub fn set_sign_in_allowed(&self, user_id: &str, allowed: bool) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            set_allowed_tx(&tx, user_id, allowed)?;
            require_an_administrator(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Adds an account to a person. With `only`, their other accounts can no longer sign in.
    pub fn add_account_to_person(
        &self,
        person_id: &str,
        account_id: &str,
        only: bool,
    ) -> Result<()> {
        let people = self.list_people()?;
        let Some(person) = people.iter().find(|p| p.user_id == person_id) else {
            bail!("This person no longer exists. Reload the page");
        };
        let Some(account) = people
            .iter()
            .filter(|p| p.user_id != person_id)
            .filter_map(Person::only_account)
            .find(|a| a.user_id == account_id)
        else {
            bail!("Choose an account that isn't already linked to someone");
        };
        if only {
            self.with_conn(|conn| {
                let tx = conn.transaction()?;
                set_allowed_tx(&tx, account_id, true)?;
                for other in &person.accounts {
                    set_allowed_tx(&tx, &other.user_id, false)?;
                }
                require_an_administrator(&tx)?;
                tx.commit()?;
                Ok(())
            })?;
        }
        // A Jellyfin account becomes the main one when it joins a person known only by Plex.
        let plex_person = person
            .accounts
            .iter()
            .any(|a| a.user_id == person_id && a.is_plex);
        if plex_person && !account.is_plex {
            self.link_user_identity(person_id, account_id, "manual")?;
        } else {
            self.link_user_identity(account_id, person_id, "manual")?;
        }
        Ok(())
    }
}

fn set_allowed_tx(conn: &Connection, user_id: &str, allowed: bool) -> Result<()> {
    let changed = conn.execute(
        &format!("UPDATE users SET sign_in_allowed = ?2 WHERE user_id = ?1 AND {CAN_SIGN_IN}"),
        params![user_id, allowed],
    )?;
    if changed == 0 {
        bail!("This account can't sign in");
    }
    if !allowed {
        // Administrator sessions from before accounts were recorded are found by name.
        conn.execute(
            "DELETE FROM auth_sessions
             WHERE COALESCE(account_user_id, scoped_user_id) = ?1
                OR (account_user_id IS NULL AND scoped_user_id IS NULL AND auth_provider != 'local'
                    AND EXISTS (SELECT 1 FROM users u WHERE u.user_id = ?1
                                AND LOWER(u.username) = LOWER(auth_sessions.username)
                                AND (u.origin = 'plex') = (auth_sessions.auth_provider = 'plex')))",
            params![user_id],
        )?;
    }
    Ok(())
}

/// Keeps at least one way into the settings.
fn require_an_administrator(conn: &Connection) -> Result<()> {
    let remains: bool = conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM admin_accounts)
                 OR EXISTS(SELECT 1 FROM users WHERE is_admin = 1 AND sign_in_allowed = 1 AND {CAN_SIGN_IN})"
        ),
        [],
        |r| r.get(0),
    )?;
    if !remains {
        bail!("At least one administrator must be able to sign in");
    }
    Ok(())
}
