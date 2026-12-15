use crate::util;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use ureq::http::Method;

#[cfg(test)]
mod tests;

struct BeszelApi {
    agent: ureq::Agent,
    hub: String,
    token: String,
}

fn response_json(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    if !response.status().is_success() {
        return Err(ureq::Error::StatusCode(response.status().as_u16()).into());
    }
    let raw = response.body_mut().read_to_string()?;
    if raw.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(&raw)?)
    }
}

fn record_patch(
    record: &Value,
    desired: &Value,
    immutable: &[&str],
) -> Result<serde_json::Map<String, Value>> {
    let mut patch = serde_json::Map::new();
    for (key, value) in desired
        .as_object()
        .context("record body is not an object")?
    {
        if !immutable.contains(&key.as_str()) && record.get(key) != Some(value) {
            patch.insert(key.clone(), value.clone());
        }
    }
    Ok(patch)
}

impl BeszelApi {
    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .agent
            .get(format!("{}{path}", self.hub))
            .header("Authorization", &self.token)
            .query_pairs(query.iter().copied())
            .call()
            .with_context(|| format!("GET {path}"))?;
        response_json(response).with_context(|| format!("GET {path}"))
    }

    fn write(&self, method: Method, path: &str, body: Value) -> Result<Value> {
        let request = ureq::http::Request::builder()
            .method(&method)
            .uri(format!("{}{path}", self.hub))
            .header("Authorization", &self.token)
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&body)?)?;
        let response = self
            .agent
            .run(request)
            .with_context(|| format!("{method} {path}"))?;
        response_json(response).with_context(|| format!("{method} {path}"))
    }

    fn find_record(&self, collection: &str, filter: &str) -> Result<Option<Value>> {
        let base = format!("/api/collections/{collection}/records");
        let mut found = self.get(&base, &[("filter", filter)])?;
        let count = found["totalItems"]
            .as_u64()
            .context("missing record count")?;
        ensure!(
            count <= 1,
            "ambiguous {collection} configuration: {count} records match"
        );
        if count == 0 {
            return Ok(None);
        }
        Ok(Some(
            found["items"]
                .as_array_mut()
                .and_then(Vec::pop)
                .context("missing matching record")?,
        ))
    }

    fn ensure_record(
        &self,
        collection: &str,
        filter: &str,
        body: Value,
        immutable: &[&str],
    ) -> Result<String> {
        let base = format!("/api/collections/{collection}/records");
        if let Some(record) = self.find_record(collection, filter)? {
            let id = record["id"].as_str().context("missing record ID")?;
            let patch = record_patch(&record, &body, immutable)?;
            if !patch.is_empty() {
                self.write(Method::PATCH, &format!("{base}/{id}"), Value::Object(patch))?;
            }
            println!("beszel-setup: {collection} converged {id}");
            Ok(id.into())
        } else {
            let record = self.write(Method::POST, &base, body)?;
            Ok(record["id"]
                .as_str()
                .context("missing created record ID")?
                .into())
        }
    }

    fn login(&mut self, email: &str, password: &str) -> Result<()> {
        let auth = self.write(
            Method::POST,
            "/api/collections/_superusers/auth-with-password",
            json!({"identity":email,"password":password}),
        )?;
        ensure!(
            auth["record"]["email"] == email,
            "unexpected Beszel identity"
        );
        self.token = auth["token"]
            .as_str()
            .context("missing Beszel auth token")?
            .to_owned();
        Ok(())
    }

    fn migrate_notifications(&self, uid: &str, email: &str) -> Result<()> {
        let Some(mut record) = self.find_record("user_settings", &format!("user = \"{uid}\""))?
        else {
            // Beszel creates settings with the user's current email on first use.
            return Ok(());
        };
        if replace_legacy_recipient(&mut record["settings"], email)? {
            let id = record["id"]
                .as_str()
                .context("missing Beszel settings ID")?;
            self.write(
                Method::PATCH,
                &format!("/api/collections/user_settings/records/{id}"),
                json!({"settings":record["settings"]}),
            )?;
        }
        Ok(())
    }
}

const LEGACY_EMAIL: &str = "mirsella@mirsella.mooo.com";

fn replace_legacy_recipient(settings: &mut Value, email: &str) -> Result<bool> {
    let Some(emails) = settings.get_mut("emails") else {
        return Ok(false);
    };
    let emails = emails
        .as_array_mut()
        .context("invalid Beszel notification emails")?;
    let old_len = emails.len();
    emails.retain(|address| address != LEGACY_EMAIL);
    if emails.len() == old_len {
        return Ok(false);
    }
    if !emails.iter().any(|address| address == email) {
        emails.push(json!(email));
    }
    Ok(true)
}

pub fn beszel(password: &Path, smtp_token: &Path, email: &str) -> Result<()> {
    ensure!(
        email.contains('@')
            && email != LEGACY_EMAIL
            && email
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"@._+-".contains(&c)),
        "invalid Beszel recipient"
    );
    let password = util::read(password)?.trim().to_owned();
    let smtp_token = util::read(smtp_token)?.trim().to_owned();
    ensure!(
        !password.is_empty() && !smtp_token.is_empty(),
        "empty Beszel credential"
    );
    let mut api = BeszelApi {
        hub: std::env::var("BESZEL_HUB").unwrap_or_else(|_| "http://127.0.0.1:8090".into()),
        agent: util::agent(30),
        token: String::new(),
    };
    for attempt in 0..60 {
        match api.get("/api/health", &[]) {
            Ok(_) => break,
            Err(e) if attempt == 59 => return Err(e).context("Beszel hub did not become ready"),
            Err(e) => {
                if attempt == 0 {
                    eprintln!("Waiting for Beszel health: {e}");
                }
            }
        }
        thread::sleep(Duration::from_secs(2));
    }
    let migrate = match api.login(email, &password) {
        Ok(()) => false,
        Err(e)
            if matches!(
                e.downcast_ref::<ureq::Error>(),
                Some(ureq::Error::StatusCode(400 | 401))
            ) =>
        {
            eprintln!("beszel-setup: checking for pre-migration superuser after rejected login");
            api.login(LEGACY_EMAIL, &password).context("beszel-setup: superuser auth failed; bootstrap with `beszel-hub superuser upsert` while beszel-hub is stopped")?;
            true
        }
        Err(e) => return Err(e),
    };
    let identities = format!("email = \"{email}\" || email = \"{LEGACY_EMAIL}\"");
    let owner = api
        .find_record("_superusers", &identities)?
        .context("missing Beszel superuser")?;
    api.write(
        Method::PATCH,
        "/api/settings",
        json!({
            "smtp":{"enabled":true,"host":"smtp.mx.cloudflare.net","port":465,"username":"api_token","authMethod":"PLAIN","tls":true,"localName":"","password":smtp_token},
            "meta":{"senderName":"Beszel","senderAddress":"noreply@voxride.com"}
        }),
    )?;
    let uid = api.ensure_record(
        "users",
        &identities,
        json!({"email":email,"password":password,"passwordConfirm":password,"name":"mirsella","username":"mirsella","role":"admin","verified":true}),
        &["password", "passwordConfirm"],
    )?;
    api.migrate_notifications(&uid, email)?;
    api.ensure_record(
        "systems",
        "name = \"predator\"",
        json!({"name":"predator","host":"127.0.0.1","port":"45876","users":[uid]}),
        &[],
    )?;
    // Login notifications go to the account itself. Rename last because the
    // change can invalidate our token. Verify the new login before returning.
    if migrate {
        let id = owner["id"]
            .as_str()
            .context("missing Beszel superuser ID")?;
        api.write(
            Method::PATCH,
            &format!("/api/collections/_superusers/records/{id}"),
            json!({"email":email}),
        )?;
        api.token.clear();
        api.login(email, &password)?;
    }
    println!("beszel-setup: mail, user and system configured");
    Ok(())
}

#[derive(Deserialize)]
struct Mount {
    name: String,
    path: String,
    users: Vec<String>,
}
#[derive(Deserialize)]
struct Nextcloud {
    sharing: PathBuf,
    mounts: Vec<Mount>,
}

pub fn validate_mount(mount: &Value, expected_path: &str) -> Result<()> {
    ensure!(
        mount["storage"] == "\\OC\\Files\\Storage\\Local"
            && mount["authentication_type"] == "null::null"
            && mount["configuration"]["datadir"] == expected_path,
        "Unexpected external mount configuration"
    );
    Ok(())
}

pub fn nextcloud(path: &Path) -> Result<()> {
    let config: Nextcloud = serde_json::from_str(&util::read(path)?)?;
    util::run(
        "nextcloud-occ",
        &[
            "app:enable",
            "files_external",
            "twofactor_backupcodes",
            "twofactor_totp",
            "suspicious_login",
        ],
    )?;
    util::run(
        "nextcloud-occ",
        &["config:import", util::path(&config.sharing)?],
    )?;
    for option in [
        "shareapi_enable_link_password_by_default",
        "shareapi_enforce_links_password",
        "shareapi_default_expire_date",
        "shareapi_enforce_expire_date",
    ] {
        util::run(
            "nextcloud-occ",
            &[
                "config:app:set",
                "core",
                option,
                "--type=boolean",
                "--value=false",
            ],
        )?;
    }
    let mounts = util::json("nextcloud-occ", &["files_external:list", "--output=json"])?;
    let mounts = mounts.as_array().context("invalid external mount list")?;
    for expected in config.mounts {
        let name = format!("/{}", expected.name);
        let mut found = mounts.iter().filter(|v| v["mount_point"] == name);
        let existing = found.next();
        ensure!(found.next().is_none(), "duplicate external mount {name}");
        if let Some(mount) = existing {
            validate_mount(mount, &expected.path)?;
        } else {
            let datadir = format!("datadir={}", expected.path);
            let mut args = vec![
                "files_external:create",
                &name,
                "local",
                "null::null",
                "--config",
                &datadir,
            ];
            let users: Vec<_> = expected
                .users
                .iter()
                .map(|u| format!("--applicable-user={u}"))
                .collect();
            args.extend(users.iter().map(String::as_str));
            util::run("nextcloud-occ", &args)?;
        }
    }
    let mounts = util::json("nextcloud-occ", &["files_external:list", "--output=json"])?;
    for mount in mounts.as_array().context("invalid external mount list")? {
        let id = match &mount["mount_id"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => bail!("missing mount ID"),
        };
        util::run(
            "nextcloud-occ",
            &["files_external:option", &id, "enable_sharing", "true"],
        )?;
    }
    Ok(())
}
