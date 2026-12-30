//! What the user set up in the home besides the model that they talk with: one that gets single tasks, those that judge calls, a search service, and who
//! works on goals. All programs of a home read it here, so that the assistant can do the same wherever it is talked with.

use crate::bounds::Reviewers;
use crate::cloud::{self, Cloud};
use crate::{search, Assistant, Choices};
use misan_plugin_crew::Setup;
use std::path::Path;

#[derive(Default)]
pub struct Services {
    pub cloud: Option<Cloud>,
    pub reviewers: Option<Reviewers>,
    pub search: Option<misan_plugin_search::Service>,
    pub crew: Option<Setup>,
    /// The variables that hold their keys.
    variables: Vec<String>,
}

impl Services {
    /// With `goes_on`, what can't be used is told to that and left out, such as one whose key is not in the environment of this program.
    pub fn read(home: &Path, choices: &Choices, goes_on: Option<&dyn Fn(&str)>) -> Result<Services, String> {
        fn or<T: Default>(done: Result<T, String>, file: &str, goes_on: Option<&dyn Fn(&str)>) -> Result<T, String> {
            done.or_else(|e| goes_on.map(|tell| tell(&format!("What {file} sets up is left out: {e}"))).map(|()| T::default()).ok_or(e))
        }
        // Without the name, since somebody may have put the key itself there.
        let variable = |file| move |name: &str| std::env::var(name).map(|k| k.trim().to_string()).map_err(|_| format!("The variable that key_env in {file} names is not set."));
        let cloud = or(Cloud::read(home, variable(cloud::FILE)), cloud::FILE, goes_on)?;
        let reviewers = or(Reviewers::beside(home, choices, variable("reviewers.json")), "reviewers.json", goes_on)?;
        let file = home.join(misan_plugin_crew::FILE);
        // Also a link that leads nowhere is one that the user meant.
        let crew = file.symlink_metadata().is_ok().then(|| Setup::read(&file, &mut |name| std::env::var(name).map_err(|_| "a variable that key_env names is not set".into()))).transpose();
        let crew = or(crew, misan_plugin_crew::FILE, goes_on)?;
        // Without the key it only can't search, which is no reason not to start.
        let (search, key_of_search) = or(search::read(home, |name| std::env::var(name).ok()).map_err(|e| e.to_string()), search::FILE, goes_on)?.unzip();
        let all = cloud.iter().filter_map(|c| c.key_env()).chain(reviewers.iter().flat_map(|r| r.names())).chain(crew.iter().flat_map(|c| c.keys().keys().map(String::as_str))).chain(key_of_search.iter().flatten().map(String::as_str));
        let variables = all.map(String::from).collect();
        Ok(Services { cloud, reviewers, search, crew, variables })
    }

    /// Takes their keys out of the environment, so that no command of the agent gets them. Call it before there are other threads, and after the key of
    /// the model itself was read, since it can be the same.
    pub fn forget_variables(&self, choices: &Choices) {
        // Claude without a named variable reads its own ones again for each other model. Its commands don't get them anyway.
        let of_claude = |n: &str| choices.url.is_none() && choices.key_env.is_none() && ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].iter().any(|v| n.eq_ignore_ascii_case(v));
        self.variables.iter().filter(|n| !of_claude(n)).for_each(|name| std::env::remove_var(name));
    }

    /// Gives them to the assistant.
    pub fn join(self, mut a: Assistant) -> Assistant {
        if let Some(c) = self.cloud {
            a = a.with_cloud(c);
        }
        if let Some(s) = self.search {
            a = a.with_search(s);
        }
        if let Some(c) = self.crew {
            a = a.with_crew(c);
        }
        if let Some(r) = self.reviewers {
            a = a.with_reviewers(r);
        }
        a
    }
}
