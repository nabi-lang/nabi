//! `nabi owner`: who may publish and yank a package, through the
//! registry API.

use crate::registry::OwnerChange;
#[allow(clippy::wildcard_imports)]
use crate::*;

/// `nabi owner [<name>] [--list | --add <login>.. | --remove <login>.. |
/// --accept] [--registry <url>]`.
pub(crate) fn cmd_owner(g: &Global, args: &[String]) -> Result<i32, String> {
    let (vals, sw, pos) = flags(
        args,
        &["--add", "-a", "--remove", "-r", "--registry"],
        &["--list", "-l", "--accept"],
    )?;
    let usage = "usage: nabi owner [<name>] [--list | --add <login> | --remove <login> | \
                 --accept] [--registry <url>]";
    let name = match pos.as_slice() {
        [n] => n.clone(),
        [] => this_package()
            .ok()
            .and_then(|(_, m)| m.name)
            .ok_or_else(|| format!("name the package: `nabi owner <name>`\n{usage}"))?,
        _ => return Err(usage.to_owned()),
    };
    let named = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !named {
        return Err(format!("`{name}` is not a package name"));
    }
    let take = |a: &str, b: &str| -> Vec<String> {
        vals.iter()
            .filter(|(k, _)| k == a || k == b)
            .map(|(_, v)| v.clone())
            .collect()
    };
    let (add, remove) = (take("--add", "-a"), take("--remove", "-r"));
    let accept = sw.iter().any(|s| s == "--accept");
    let list = sw.iter().any(|s| s == "--list" || s == "-l");
    let changes = usize::from(!add.is_empty() || !remove.is_empty()) + usize::from(accept);
    if changes + usize::from(list) > 1 {
        return Err(format!(
            "give at most one of `--list`, `--add`/`--remove` and `--accept`\n{usage}"
        ));
    }
    if g.offline {
        return Err("`nabi owner` asks the registry API; drop `--offline`".to_owned());
    }
    let reg = val(&vals, "--registry");
    if changes == 0 {
        let api = registry::api(&home(), &index_url(reg), g.quiet)?;
        let (owners, orgs) = registry::owners(&api, &name)?;
        for o in &owners {
            println!("{o}");
        }
        for o in &orgs {
            println!("{o} (organisation)");
        }
        if owners.is_empty() && orgs.is_empty() && !g.quiet {
            term::note(&format!(
                "{name} has no owner on record at {api}; the registry's admins manage it"
            ));
        }
        return Ok(0);
    }
    let (api, token) = api_token(g, reg)?;
    if accept {
        registry::owner_api(&api, &token, &name, "", OwnerChange::Accept)?;
        if !g.quiet {
            term::status("Accepted", &format!("the invitation to own {name}"));
        }
        return Ok(0);
    }
    for login in &add {
        let answer = registry::owner_api(&api, &token, &name, login, OwnerChange::Add)?;
        if !g.quiet {
            if answer == "Invited" {
                term::status(
                    "Invited",
                    &format!(
                        "{login} to own {name}; they own it once they accept (`nabi owner {name} \
                         --accept`)"
                    ),
                );
            } else {
                term::status("Added", &format!("{login} as an owner of {name}"));
            }
        }
    }
    for login in &remove {
        registry::owner_api(&api, &token, &name, login, OwnerChange::Remove)?;
        if !g.quiet {
            term::status("Removed", &format!("{login} from the owners of {name}"));
        }
    }
    Ok(0)
}
