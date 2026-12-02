//! Which app a command runs on (WP-CLI spec §4.1). Names find, ids
//! reference: `@wst_…` / `@dpl_…` never guess; a name matches one app or
//! the error lists every match with its id.

use anyhow::{bail, Result};
use serde_json::Value;

/// One app of the org: a WordPress site or a container deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// `wst_…` for a site (it names whichever lease the site runs on
    /// now), `dpl_…` for a deployment, `gpu_…` for a GPU deploy.
    pub id: String,
    pub name: String,
    pub wordpress: bool,
    /// For messages: "WordPress", "container", the template name.
    pub kind: String,
    pub status: String,
    pub client: Option<String>,
    pub url: Option<String>,
}

/// The org's apps, from `/wordpress/sites` and `/deployments`.
#[derive(Debug, Default)]
pub struct OrgApps {
    sites: Vec<App>,
    /// Deployments that aren't a site's own lease (those are reached
    /// through the site), and haven't ended.
    leases: Vec<App>,
    /// Every deployment, for `@dpl_…` (a site's lease included).
    all_leases: Vec<App>,
    /// A site's slug (its address: `shop-a1b2.aoraki.site`) → its id, so
    /// the name people copy from the URL works too.
    site_slugs: Vec<(String, String)>,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().map(String::from)
}

const WORDPRESS_TEMPLATE: &str = "wordpress-site";

impl OrgApps {
    pub fn from_json(sites: &Value, deployments: &Value) -> Self {
        let mut out = OrgApps::default();
        for v in sites["sites"].as_array().into_iter().flatten() {
            let Some(id) = s(v, "id") else { continue };
            if let Some(slug) = s(v, "slug") {
                out.site_slugs.push((slug, id.clone()));
            }
            out.sites.push(App {
                name: s(v, "name")
                    .or_else(|| s(v, "slug"))
                    .unwrap_or_else(|| id.clone()),
                id,
                wordpress: true,
                kind: "WordPress".into(),
                status: s(v, "status").unwrap_or_default(),
                client: s(v, "client_label"),
                url: s(v, "primary_url"),
            });
        }
        for v in deployments.as_array().into_iter().flatten() {
            let Some(id) = s(v, "hex_id") else { continue };
            let template = s(v, "template");
            let wordpress = template.as_deref() == Some(WORDPRESS_TEMPLATE);
            let app = App {
                name: s(v, "name").unwrap_or_else(|| id.clone()),
                id,
                wordpress,
                kind: match (&template, wordpress) {
                    (_, true) => "WordPress".into(),
                    (Some(t), false) => t.clone(),
                    (None, false) => "container".into(),
                },
                status: s(v, "status").unwrap_or_default(),
                client: None,
                url: s(v, "default_domain").map(|d| format!("https://{d}")),
            };
            if !wordpress && v["ended_at"].is_null() {
                out.leases.push(app.clone());
            }
            out.all_leases.push(app);
        }
        out
    }

    fn apps(&self) -> impl Iterator<Item = &App> {
        self.sites.iter().chain(self.leases.iter())
    }

    /// The apps a target names (`None`: no `@`). More than one only for
    /// `@all` and `@client:…`.
    pub fn find(&self, target: Option<&str>, org: &str) -> Result<Vec<App>> {
        let list = |apps: Vec<&App>| {
            apps.iter()
                .map(|a| format!("  @{}  {}  {}", a.id, a.name, a.kind))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let Some(t) = target else {
            let apps: Vec<&App> = self.apps().collect();
            return match apps[..] {
                [one] => Ok(vec![one.clone()]),
                [] => bail!("{org} has no apps yet"),
                _ => bail!(
                    "{org} has {} apps; name one first, e.g. `aoraki @{} …`:\n{}",
                    apps.len(),
                    apps[0].name,
                    list(apps)
                ),
            };
        };
        if t == "all" {
            if self.sites.is_empty() {
                bail!("{org} has no WordPress sites");
            }
            return Ok(self.sites.clone());
        }
        if let Some(client) = t.strip_prefix("client:") {
            let hits: Vec<App> = self
                .sites
                .iter()
                .filter(|a| {
                    a.client
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(client))
                })
                .cloned()
                .collect();
            if hits.is_empty() {
                bail!("no sites in {org} have the client label '{client}'");
            }
            return Ok(hits);
        }
        let by_id = |apps: &[App]| apps.iter().find(|a| a.id == t).cloned();
        if t.starts_with("wst_") {
            return by_id(&self.sites)
                .map(|a| vec![a])
                .ok_or_else(|| anyhow::anyhow!("no site {t} in {org} (or not one you can reach)"));
        }
        if t.starts_with("dpl_") {
            return by_id(&self.all_leases).map(|a| vec![a]).ok_or_else(|| {
                anyhow::anyhow!("no deployment {t} in {org} (or not one you can reach)")
            });
        }
        if t.starts_with("gpu_") {
            return Ok(vec![App {
                id: t.to_string(),
                name: t.to_string(),
                wordpress: false,
                kind: "GPU".into(),
                status: String::new(),
                client: None,
                url: None,
            }]);
        }
        let hits: Vec<&App> = self
            .apps()
            .filter(|a| a.name.eq_ignore_ascii_case(t))
            .collect();
        if hits.is_empty() {
            // The site's slug, as in its address.
            if let Some((_, id)) = self
                .site_slugs
                .iter()
                .find(|(slug, _)| slug.eq_ignore_ascii_case(t))
            {
                if let Some(a) = self.sites.iter().find(|a| &a.id == id) {
                    return Ok(vec![a.clone()]);
                }
            }
        }
        match hits[..] {
            [one] => Ok(vec![one.clone()]),
            [] => bail!("no app called '{t}' in {org}; the console lists them (or use its id: @wst_…, @dpl_…)"),
            _ => bail!(
                "{} apps in {org} are called '{t}'; use an id:\n{}",
                hits.len(),
                list(hits)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn org() -> OrgApps {
        OrgApps::from_json(
            &json!({ "sites": [
                { "id": "wst_1", "name": "shop", "slug": "shop-a1b2", "status": "live", "client_label": "Acme" },
                { "id": "wst_2", "name": "blog", "slug": "blog-c3d4", "status": "live", "client_label": "acme" },
                { "id": "wst_3", "name": "api", "slug": "api-e5f6", "status": "live" },
            ]}),
            &json!([
                { "hex_id": "dpl_s1", "name": "shop-a1b2", "status": "active", "template": "wordpress-site", "ended_at": null },
                { "hex_id": "dpl_9", "name": "api", "status": "active", "template": null, "ended_at": null },
                { "hex_id": "dpl_old", "name": "gone", "status": "closed", "template": null, "ended_at": "2026-01-01T00:00:00Z" },
            ]),
        )
    }

    fn ids(r: Result<Vec<App>>) -> Vec<String> {
        r.unwrap().into_iter().map(|a| a.id).collect()
    }

    #[test]
    fn targets_resolve() {
        let o = org();
        // A name: one match (case ignored).
        assert_eq!(ids(o.find(Some("Shop"), "Org")), ["wst_1"]);
        // Ids reference exactly; a site's lease by its own id is WordPress.
        assert_eq!(ids(o.find(Some("wst_2"), "Org")), ["wst_2"]);
        let lease = o.find(Some("dpl_s1"), "Org").unwrap();
        assert!(lease[0].wordpress);
        assert!(o.find(Some("wst_nope"), "Org").is_err());
        assert!(
            o.find(Some("dpl_old"), "Org").is_ok(),
            "an id still finds an ended one"
        );
        // Two apps called `api` (a site and a container): listed, with ids.
        let err = o.find(Some("api"), "Org").unwrap_err().to_string();
        assert!(err.contains("@wst_3") && err.contains("@dpl_9"), "{err}");
        // A site's slug (its address) finds the site, never its lease as a
        // second app.
        assert_eq!(ids(o.find(Some("shop-a1b2"), "Org")), ["wst_1"]);
        // @all: every site; @client: by label, case ignored.
        assert_eq!(ids(o.find(Some("all"), "Org")), ["wst_1", "wst_2", "wst_3"]);
        assert_eq!(ids(o.find(Some("client:ACME"), "Org")), ["wst_1", "wst_2"]);
        assert!(o.find(Some("client:none"), "Org").is_err());
        // No target: only with exactly one app.
        let err = o.find(None, "Org").unwrap_err().to_string();
        assert!(err.contains("has 4 apps"), "{err}");
        let one = OrgApps::from_json(
            &json!({ "sites": [{ "id": "wst_1", "name": "shop" }] }),
            &json!([]),
        );
        assert_eq!(ids(one.find(None, "Org")), ["wst_1"]);
        // Unknown name.
        assert!(o.find(Some("nope"), "Org").is_err());
    }
}
