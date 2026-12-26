//! Whether what has to be loaded fits on the graphics card, by the sizes that the user gives. Nothing is loaded to find out.

use misan_plugin_training::measure::fits;
use misan_plugin_upkeep::{Computer, LocalModel};
use serde::Deserialize;

/// All in megabytes, and each can be left out. Then nobody can say whether it fits.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Memory {
    /// What there is for the model, its guard and the training together.
    free: Option<u64>,
    /// Or what the card has in all. Then the card is asked how much other programs take.
    card: Option<u64>,
    model: Option<u64>,
    guard: Option<u64>,
    training: Option<u64>,
}

/// What is on the card at the same time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Load {
    Training,
    ModelWithGuard,
}

impl Memory {
    async fn room(&self, has_guard: bool, computer: &dyn Computer, local: &LocalModel) -> Option<u64> {
        if self.free.is_some() {
            return self.free;
        }
        let card = self.card?;
        // With several cards, nobody knows which one the model is on.
        let [now] = computer.cards().await[..] else { return None };
        // The model itself and its guard make room, or are counted already.
        let own = match (computer.loaded(local).await, has_guard) {
            (true, true) => self.model? + self.guard?,
            (true, false) => self.model?,
            (false, _) => 0,
        };
        Some(card.saturating_sub(now.memory_mb.saturating_sub(own)))
    }

    /// Says that it fits, or that nobody can say so. An error says that it does not. `has_guard`: the model runs with a guard when it runs.
    pub async fn says(&self, load: Load, has_guard: bool, computer: &dyn Computer, local: &LocalModel) -> Result<String, String> {
        let (what, parts) = match load {
            Load::Training => ("the training", vec![("the training", self.training)]),
            Load::ModelWithGuard => ("the guard beside the model", vec![("the model", self.model), ("its guard", self.guard)]),
        };
        let parts: Option<Vec<_>> = parts.into_iter().map(|(name, mb)| Some((name, mb?))).collect();
        let Some(parts) = parts else {
            return Ok(format!("Whether {what} fits on the graphics card is not known, since its size is not given under `memory` in {}.", super::SETTINGS));
        };
        let Some(room) = self.room(has_guard, computer, local).await else {
            return Ok(format!("Whether {what} fits on the graphics card is not known, since nothing says how much room there is."));
        };
        fits(room, &parts)?;
        Ok(format!("By the sizes that you gave, {what} fits on the graphics card: {} of {room} MB.", parts.iter().map(|p| p.1).sum::<u64>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use misan_plugin_upkeep::Card;

    /// What the cards hold, and whether the model is loaded.
    struct Pc(Vec<u64>, bool);

    impl Computer for Pc {
        fn loaded<'a>(&'a self, _: &'a LocalModel) -> BoxFuture<'a, bool> {
            Box::pin(async { self.1 })
        }
        fn cards(&self) -> BoxFuture<'_, Vec<Card>> {
            Box::pin(async { self.0.iter().map(|mb| Card { percent: 0, memory_mb: *mb }).collect() })
        }
    }

    /// I4, by the numbers alone.
    #[tokio::test]
    async fn a_guard_that_does_not_fit_beside_the_model_is_told_with_the_numbers() {
        let local = LocalModel { address: "http://127.0.0.1:1".into(), model: None, key: None };
        let of = |text: &str| serde_json::from_str::<Memory>(text).unwrap();
        let all = of(r#"{"card": 12000, "model": 8000, "guard": 3000, "training": 10000}"#);
        let guard = |pc: Pc| { let (all, local) = (all.clone(), local.clone()); async move { all.says(Load::ModelWithGuard, false, &pc, &local).await } };
        assert!(guard(Pc(vec![9_000], true)).await.unwrap().contains("fits on the graphics card: 11000 of 11000 MB"));
        let no = guard(Pc(vec![9_500], true)).await.unwrap_err();
        assert!(no.contains("it has 10500 MB, and 11000 MB are needed") && no.contains("its guard 3000 MB"), "{no}");
        // What is there without the model is by others.
        assert!(guard(Pc(vec![1_500], false)).await.is_err());
        // The model makes room for the training.
        assert!(all.says(Load::Training, false, &Pc(vec![9_500], true), &local).await.is_ok());
        assert!(all.says(Load::Training, false, &Pc(vec![10_500], true), &local).await.is_err());
        // And so does a guard that is loaded with it.
        let with_guard = |mb: u64, load| { let (all, local) = (all.clone(), local.clone()); async move { all.says(load, true, &Pc(vec![mb], true), &local).await } };
        assert!(with_guard(12_000, Load::ModelWithGuard).await.unwrap().contains("11000 of 11000 MB"));
        assert!(with_guard(13_000, Load::Training).await.unwrap().contains("10000 of 10000 MB") && with_guard(13_500, Load::Training).await.is_err());
        let unknown = of(r#"{"card": 12000, "model": 8000, "training": 10000}"#);
        assert!(unknown.says(Load::Training, true, &Pc(vec![11_500], true), &local).await.unwrap().contains("not known"));
        // The user knows best, and the card is not asked.
        let free = of(r#"{"free": 11000, "card": 1, "model": 8000, "guard": 3000}"#);
        assert!(free.says(Load::ModelWithGuard, false, &Pc(vec![], false), &local).await.unwrap().contains("11000 of 11000"));
        // Without a number or with cards that can't be told apart, it says that it does not know.
        assert!(free.says(Load::Training, false, &Pc(vec![], false), &local).await.unwrap().contains("not known"));
        for cards in [vec![], vec![1, 2]] {
            assert!(guard(Pc(cards, true)).await.unwrap().contains("not known"));
        }
        assert!(Memory::default().says(Load::ModelWithGuard, false, &Pc(vec![1], true), &local).await.unwrap().contains("not known"));
    }
}
