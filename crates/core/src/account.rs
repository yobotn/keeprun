//! The Windows account an app runs as. Only accounts without a password: the two built-in
//! service accounts and managed service accounts, so Keeprun never stores one.

pub const NETWORK_SERVICE: &str = r"NT AUTHORITY\NetworkService";
pub const LOCAL_SERVICE: &str = r"NT AUTHORITY\LocalService";

/// The account named by `text`, in the form it is saved in. None is LocalSystem, the default:
/// an empty text, "none" or "LocalSystem".
pub fn parse(text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    let short = {
        let t = text.to_ascii_lowercase().replace(' ', "");
        t.strip_prefix(r"ntauthority\")
            .or_else(|| t.strip_prefix(r".\"))
            .unwrap_or(&t)
            .to_string()
    };
    match short.as_str() {
        "" | "none" | "system" | "localsystem" => return Ok(None),
        "networkservice" => return Ok(Some(NETWORK_SERVICE.into())),
        "localservice" => return Ok(Some(LOCAL_SERVICE.into())),
        _ => {}
    }
    let managed = text.split_once('\\').filter(|(domain, name)| {
        let plain = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        plain(domain) && name.strip_suffix('$').is_some_and(plain)
    });
    match managed {
        Some(_) => Ok(Some(text.into())),
        None => Err(format!(
            "An app cannot run as \"{text}\". Use NetworkService, LocalService, or a managed \
             service account written as DOMAIN\\name$. Accounts with a password are not \
             supported, because Keeprun would have to store it."
        )),
    }
}

/// `DOMAIN` and `name$` of a saved account.
pub fn parts(account: &str) -> (&str, &str) {
    account.split_once('\\').unwrap_or((".", account))
}

/// Whether the account is one of the two built-in service accounts.
pub fn is_builtin(account: &str) -> bool {
    account == NETWORK_SERVICE || account == LOCAL_SERVICE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_accounts_without_a_password() {
        for t in ["", " none ", "LocalSystem", r"NT AUTHORITY\SYSTEM"] {
            assert_eq!(parse(t), Ok(None), "{t}");
        }
        for t in [
            "networkservice",
            "Network Service",
            r"NT AUTHORITY\NETWORK SERVICE",
        ] {
            assert_eq!(parse(t), Ok(Some(NETWORK_SERVICE.into())), "{t}");
        }
        assert_eq!(parse("LocalService"), Ok(Some(LOCAL_SERVICE.into())));
        assert_eq!(
            parse(r"CONTOSO\web-app$"),
            Ok(Some(r"CONTOSO\web-app$".into()))
        );
        assert_eq!(parts(r"CONTOSO\web-app$"), ("CONTOSO", "web-app$"));
    }

    #[test]
    fn refuses_accounts_that_need_a_password_and_odd_names() {
        for t in [
            r"CONTOSO\jdoe",
            "jdoe",
            "web-app$",
            r"CONTOSO\$",
            r"\web$",
            "CONTOSO\\a\" & calc $",
            r"A\B\c$",
        ] {
            assert!(parse(t).is_err(), "{t}");
        }
    }
}
