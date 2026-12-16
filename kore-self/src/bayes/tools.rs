//! `self_belief_prob`, `self_belief_update`, `self_bandit_choose`, `self_bandit_reward` (docs/BAYES_RL.md).

use super::bandit::{Arm, Bandit, METHODS};
use crate::learners::Rng;
use crate::log_tools::{err, text};
use serde_json::{json, Value};

pub const TOOLS: [&str; 4] = ["self_belief_prob", "self_belief_update", "self_bandit_choose", "self_bandit_reward"];
const MAX_ARMS: usize = 64;

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Some(match run(name, a, owner) {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

fn req<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| format!("'{k}' is required"))
}

fn opt_f(a: &Value, k: &str) -> Result<Option<f64>, String> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("'{k}' must be a number")),
    }
}

fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

fn run(name: &str, a: &Value, owner: &str) -> Result<Value, String> {
    crate::safety::validate_owner(owner)?;
    match name {
        "self_belief_prob" => prob(a, owner),
        "self_belief_update" => update(a, owner),
        "self_bandit_choose" => choose(a, owner),
        _ => reward(a, owner),
    }
}

fn describe(claim: &str, b: &super::Beta, version: u64) -> Value {
    let (lo, hi) = b.interval(0.9);
    let l = b.log10_bf();
    json!({"claim": claim, "posterior_mean": r6(b.mean()), "interval_90": [r6(lo), r6(hi)], "evidence_count": b.n,
        "alpha": r6(b.a), "beta": r6(b.b), "prior": [b.a0, b.b0], "log10_bf": r6(l), "evidence_strength": super::jeffreys_label(l),
        "belief_version": version,
        "method": "Beta-Bernoulli posterior; 90% equal-tailed credible interval; Bayes factor against p = 0.5"})
}

fn prob(a: &Value, owner: &str) -> Result<Value, String> {
    let claim = req(a, "claim")?;
    let as_of = match a.get("as_of_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("'as_of_version' must be a non-negative integer")?),
    };
    let rows = super::updates(owner)?;
    let latest = rows.last().and_then(|r| r["version"].as_u64()).unwrap_or(0);
    if let Some(v) = as_of {
        if v > latest {
            return Err(format!("as_of_version {v} does not exist (latest belief version is {latest})"));
        }
    }
    let b = super::posterior(&rows, claim, as_of);
    Ok(describe(claim, &b, as_of.unwrap_or(latest)))
}

fn update(a: &Value, owner: &str) -> Result<Value, String> {
    let claim = req(a, "claim")?;
    let support = match req(a, "outcome")? {
        "support" => true,
        "contradict" => false,
        o => return Err(format!("'outcome' must be support or contradict, not '{o}'")),
    };
    let w = opt_f(a, "weight")?.unwrap_or(1.0);
    if !(w > 0.0 && w <= 10.0) {
        return Err("'weight' must be in (0, 10]".into());
    }
    let ev = req(a, "evidence_event").map_err(|_| "'evidence_event' is required: an update must cite an existing event of the versioned log".to_string())?;
    let log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
    if !log.has_event(ev) {
        return Err(format!("evidence_event '{ev}' is not an event of the versioned log; update refused"));
    }
    drop(log);
    let rows = super::updates(owner)?;
    let first = rows.iter().find(|r| r["claim"].as_str() == Some(claim));
    let (pa, pb) = (opt_f(a, "prior_alpha")?, opt_f(a, "prior_beta")?);
    let prior = match first {
        Some(r) => {
            let cur = (r["prior_a"].as_f64().unwrap_or(1.0), r["prior_b"].as_f64().unwrap_or(1.0));
            if pa.map_or(false, |x| x != cur.0) || pb.map_or(false, |x| x != cur.1) {
                return Err(format!("claim '{claim}' already has prior Beta({}, {}); the prior is set on the first update only", cur.0, cur.1));
            }
            cur
        }
        None => (pa.unwrap_or(1.0), pb.unwrap_or(1.0)),
    };
    if !(prior.0 > 0.0 && prior.1 > 0.0 && prior.0 <= 1000.0 && prior.1 <= 1000.0) {
        return Err("prior_alpha and prior_beta must be in (0, 1000]".into());
    }
    let before = super::posterior(&rows, claim, None);
    let v = super::append_update(owner, claim, support, w, ev, prior)?;
    let after = super::posterior(&super::updates(owner)?, claim, None);
    let mut out = describe(claim, &after, v);
    out["previous_mean"] = json!(r6(before.mean()));
    out["evidence_event"] = json!(ev);
    Ok(out)
}

// ---------- bandits ----------

fn arms_path(owner: &str) -> std::path::PathBuf {
    super::dir(owner).join("bandit_arms.kore")
}

/// All rows, and the problem's bandit when it exists.
fn load(owner: &str, problem: &str) -> Result<(Vec<Value>, Option<Bandit>), String> {
    let rows = crate::kore_rows::read(&arms_path(owner))?;
    let mine: Vec<&Value> = rows.iter().filter(|r| r["problem"].as_str() == Some(problem)).collect();
    let b = mine.first().map(|r0| Bandit {
        method: r0["method"].as_str().unwrap_or("thompson").to_string(),
        discount: r0["discount"].as_f64().unwrap_or(1.0),
        epsilon: r0["epsilon"].as_f64().unwrap_or(0.1),
        arms: mine
            .iter()
            .map(|r| Arm {
                name: r["arm"].as_str().unwrap_or("").to_string(),
                alpha: r["alpha"].as_f64().unwrap_or(1.0),
                beta: r["beta"].as_f64().unwrap_or(1.0),
                pulls: r["pulls"].as_u64().unwrap_or(0),
                reward_sum: r["reward_sum"].as_f64().unwrap_or(0.0),
            })
            .collect(),
    });
    Ok((rows, b))
}

fn save(owner: &str, problem: &str, rows: Vec<Value>, b: &Bandit) -> Result<(), String> {
    std::fs::create_dir_all(super::dir(owner)).map_err(|e| e.to_string())?;
    let now = crate::versioned::now_iso();
    let mut out: Vec<Value> = rows.into_iter().filter(|r| r["problem"].as_str() != Some(problem)).collect();
    for a in &b.arms {
        out.push(json!({"problem": problem, "arm": a.name, "method": b.method, "discount": b.discount, "epsilon": b.epsilon,
            "alpha": a.alpha, "beta": a.beta, "pulls": a.pulls, "reward_sum": a.reward_sum, "updated_at": now}));
    }
    crate::kore_rows::write(&arms_path(owner), &out)
}

fn arm_view(b: &Bandit) -> Vec<Value> {
    b.arms
        .iter()
        .map(|a| json!({"arm": a.name, "pulls": a.pulls, "posterior_mean": r6(a.alpha / (a.alpha + a.beta)), "mean_reward": r6(a.mean_reward())}))
        .collect()
}

fn choose(a: &Value, owner: &str) -> Result<Value, String> {
    let problem = req(a, "problem")?;
    let names: Vec<String> = match a.get("arms") {
        Some(Value::Array(v)) => v.iter().map(|x| x.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or("'arms' must be non-empty strings")).collect::<Result<_, _>>()?,
        _ => return Err("'arms' is required: an array of arm names".into()),
    };
    let mut uniq = names.clone();
    uniq.sort();
    uniq.dedup();
    if uniq.is_empty() || uniq.len() != names.len() || names.len() > MAX_ARMS {
        return Err(format!("'arms' must hold 1..{MAX_ARMS} distinct names"));
    }
    let (rows, existing) = load(owner, problem)?;
    let mut changed = existing.is_none();
    let mut b = match existing {
        Some(b) => {
            for k in ["method", "discount", "epsilon"] {
                if a.get(k).map_or(false, |v| !v.is_null()) {
                    let same = match k {
                        "method" => a[k].as_str() == Some(b.method.as_str()),
                        "discount" => a[k].as_f64() == Some(b.discount),
                        _ => a[k].as_f64() == Some(b.epsilon),
                    };
                    if !same {
                        return Err(format!("problem '{problem}' already uses method {} (discount {}, epsilon {}); parameters are fixed on the first choose", b.method, b.discount, b.epsilon));
                    }
                }
            }
            b
        }
        None => {
            let m = a.get("method").and_then(|v| v.as_str()).unwrap_or("thompson");
            if !METHODS.contains(&m) {
                return Err(format!("'method' must be one of {}", METHODS.join(", ")));
            }
            let mut b = Bandit::new(m, 0);
            if let Some(d) = opt_f(a, "discount")? {
                if !(d > 0.0 && d <= 1.0) {
                    return Err("'discount' must be in (0, 1]".into());
                }
                b.discount = d;
            }
            if let Some(e) = opt_f(a, "epsilon")? {
                if !(0.0..=1.0).contains(&e) {
                    return Err("'epsilon' must be in [0, 1]".into());
                }
                b.epsilon = e;
            }
            b
        }
    };
    for n in &names {
        if !b.arms.iter().any(|x| &x.name == n) {
            if b.arms.len() >= MAX_ARMS {
                return Err(format!("problem '{problem}' already has {MAX_ARMS} arms"));
            }
            b.arms.push(Arm::new(n));
            changed = true;
        }
    }
    let among: Vec<usize> = names.iter().map(|n| b.arms.iter().position(|x| &x.name == n).unwrap_or(0)).collect();
    let seed = match a.get("seed").and_then(|v| v.as_u64()) {
        Some(s) => s,
        None => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0) ^ super::fnv(problem),
    };
    let i = b.choose_among(&among, &mut Rng::new(seed));
    if changed {
        save(owner, problem, rows, &b)?;
    }
    Ok(json!({"problem": problem, "chosen": b.arms[i].name, "method": b.method, "discount": b.discount, "epsilon": b.epsilon, "arms": arm_view(&b),
        "note": "report the result with self_bandit_reward (reward in [0, 1])"}))
}

fn reward(a: &Value, owner: &str) -> Result<Value, String> {
    let problem = req(a, "problem")?;
    let arm = req(a, "arm")?;
    let r = opt_f(a, "reward")?.ok_or("'reward' is required (0..1)")?;
    if !(0.0..=1.0).contains(&r) {
        return Err("'reward' must be in [0, 1]".into());
    }
    let (rows, b) = load(owner, problem)?;
    let mut b = b.ok_or_else(|| format!("unknown problem '{problem}' (call self_bandit_choose first)"))?;
    let i = b.arms.iter().position(|x| x.name == arm).ok_or_else(|| format!("unknown arm '{arm}' for problem '{problem}'"))?;
    b.reward(i, r);
    save(owner, problem, rows, &b)?;
    Ok(json!({"problem": problem, "arm": arm, "reward": r, "method": b.method, "arms": arm_view(&b)}))
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({"name": "self_belief_prob",
          "description": "Posterior probability of a claim (fact:, rule:, kg: edge or any key): Beta-Bernoulli posterior mean, 90% credible interval, evidence count and Bayes-factor evidence strength",
          "inputSchema": {"type": "object", "properties": {
            "claim": {"type": "string"},
            "as_of_version": {"type": "integer", "minimum": 0, "description": "Read the belief as it was at this belief version"}}, "required": ["claim"]}}),
        json!({"name": "self_belief_update",
          "description": "Update a claim's Beta posterior with one weighted support or contradict evidence event; must cite an existing event of the versioned log (refused otherwise); stored as typed .kore",
          "inputSchema": {"type": "object", "properties": {
            "claim": {"type": "string"},
            "outcome": {"type": "string", "enum": ["support", "contradict"]},
            "weight": {"type": "number", "description": "Evidence weight in (0, 10], default 1"},
            "evidence_event": {"type": "string", "description": "Event id of the versioned log"},
            "prior_alpha": {"type": "number", "description": "Prior alpha (first update only), default 1"},
            "prior_beta": {"type": "number", "description": "Prior beta (first update only), default 1"}}, "required": ["claim", "outcome", "evidence_event"]}}),
        json!({"name": "self_bandit_choose",
          "description": "Choose the next arm to try for a problem (Thompson sampling by default; discounted_thompson, ucb1, epsilon_greedy, random also available) from Beta posteriors stored as typed .kore",
          "inputSchema": {"type": "object", "properties": {
            "problem": {"type": "string"},
            "arms": {"type": "array", "items": {"type": "string"}},
            "method": {"type": "string", "enum": METHODS},
            "discount": {"type": "number", "description": "Decay toward the prior per reward (discounted_thompson, default 0.98)"},
            "epsilon": {"type": "number", "description": "Exploration rate for epsilon_greedy, default 0.1"},
            "seed": {"type": "integer", "minimum": 0}}, "required": ["problem", "arms"]}}),
        json!({"name": "self_bandit_reward",
          "description": "Record the reward (0..1) of an arm chosen for a problem; updates its Beta posterior (typed .kore)",
          "inputSchema": {"type": "object", "properties": {
            "problem": {"type": "string"}, "arm": {"type": "string"}, "reward": {"type": "number", "minimum": 0, "maximum": 1}}, "required": ["problem", "arm", "reward"]}}),
    ]
}
