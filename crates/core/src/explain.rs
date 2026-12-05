//! Structured representation and JSON parser for PostgreSQL `EXPLAIN (FORMAT JSON)`
//! and `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` execution plans.

use serde::{Deserialize, Serialize};

use crate::{QuerynError, Result};

/// Top-level PostgreSQL execution plan returned by `EXPLAIN (FORMAT JSON)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplainPlan {
    pub root: PlanNode,
    pub planning_time_ms: Option<f64>,
    pub execution_time_ms: Option<f64>,
    pub raw_json: String,
}

/// A single operator node inside a PostgreSQL execution plan tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanNode {
    pub node_type: String,
    pub relation_name: Option<String>,
    pub schema: Option<String>,
    pub alias: Option<String>,
    pub index_name: Option<String>,
    pub startup_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub plan_rows: Option<f64>,
    pub actual_rows: Option<f64>,
    pub actual_total_time_ms: Option<f64>,
    pub actual_loops: Option<f64>,
    pub shared_hit_blocks: Option<i64>,
    pub shared_read_blocks: Option<i64>,
    pub filter: Option<String>,
    pub index_cond: Option<String>,
    pub children: Vec<PlanNode>,
}

impl PlanNode {
    /// True if this node is a full sequential table scan.
    pub fn is_seq_scan(&self) -> bool {
        self.node_type == "Seq Scan"
    }

    /// True if actual row count differs from estimated plan rows by >= 10x (when analyzed).
    pub fn has_large_row_estimate_error(&self) -> bool {
        let (Some(est), Some(act)) = (self.plan_rows, self.actual_rows) else {
            return false;
        };
        let max_v = est.max(act);
        let min_v = est.min(act).max(1.0);
        max_v >= 100.0 && (max_v / min_v) >= 10.0
    }

    /// Flatten the plan tree into `(depth, &PlanNode)` rows for UI rendering.
    pub fn flatten(&self) -> Vec<(usize, &PlanNode)> {
        let mut out = Vec::new();
        self.flatten_into(0, &mut out);
        out
    }

    fn flatten_into<'a>(&'a self, depth: usize, out: &mut Vec<(usize, &'a PlanNode)>) {
        out.push((depth, self));
        for child in &self.children {
            child.flatten_into(depth + 1, out);
        }
    }
}

/// Parse the JSON text returned by `EXPLAIN (FORMAT JSON)` into an [`ExplainPlan`].
pub fn parse_explain_json(raw_json: &str) -> Result<ExplainPlan> {
    let val: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| QuerynError::Query(format!("failed to parse EXPLAIN JSON: {e}")))?;

    let first = val
        .as_array()
        .and_then(|arr| arr.first())
        .ok_or_else(|| QuerynError::Query("EXPLAIN JSON did not contain a plan array".into()))?;

    let plan_obj = first
        .get("Plan")
        .ok_or_else(|| QuerynError::Query("EXPLAIN JSON missing 'Plan' object".into()))?;

    let root = parse_plan_node(plan_obj)?;
    let planning_time_ms = first.get("Planning Time").and_then(|v| v.as_f64());
    let execution_time_ms = first.get("Execution Time").and_then(|v| v.as_f64());

    let pretty = serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw_json.to_string());

    Ok(ExplainPlan {
        root,
        planning_time_ms,
        execution_time_ms,
        raw_json: pretty,
    })
}

fn parse_plan_node(v: &serde_json::Value) -> Result<PlanNode> {
    let node_type = v
        .get("Node Type")
        .and_then(|x| x.as_str())
        .unwrap_or("Unknown")
        .to_string();

    let mut children = Vec::new();
    if let Some(arr) = v.get("Plans").and_then(|x| x.as_array()) {
        for child_val in arr {
            children.push(parse_plan_node(child_val)?);
        }
    }

    Ok(PlanNode {
        node_type,
        relation_name: v
            .get("Relation Name")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        schema: v.get("Schema").and_then(|x| x.as_str()).map(str::to_string),
        alias: v.get("Alias").and_then(|x| x.as_str()).map(str::to_string),
        index_name: v
            .get("Index Name")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        startup_cost: v.get("Startup Cost").and_then(|x| x.as_f64()),
        total_cost: v.get("Total Cost").and_then(|x| x.as_f64()),
        plan_rows: v.get("Plan Rows").and_then(|x| x.as_f64()),
        actual_rows: v.get("Actual Rows").and_then(|x| x.as_f64()),
        actual_total_time_ms: v.get("Actual Total Time").and_then(|x| x.as_f64()),
        actual_loops: v.get("Actual Loops").and_then(|x| x.as_f64()),
        shared_hit_blocks: v.get("Shared Hit Blocks").and_then(|x| x.as_i64()),
        shared_read_blocks: v.get("Shared Read Blocks").and_then(|x| x.as_i64()),
        filter: v.get("Filter").and_then(|x| x.as_str()).map(str::to_string),
        index_cond: v
            .get("Index Cond")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_explain_analyze_json() {
        let sample = r#"[
          {
            "Plan": {
              "Node Type": "Limit",
              "Startup Cost": 0.0,
              "Total Cost": 12.5,
              "Plan Rows": 10,
              "Actual Rows": 10,
              "Actual Total Time": 0.42,
              "Actual Loops": 1,
              "Plans": [
                {
                  "Node Type": "Seq Scan",
                  "Relation Name": "users",
                  "Schema": "public",
                  "Plan Rows": 50,
                  "Actual Rows": 5000,
                  "Actual Total Time": 0.35,
                  "Shared Hit Blocks": 12,
                  "Shared Read Blocks": 2
                }
              ]
            },
            "Planning Time": 0.15,
            "Execution Time": 0.45
          }
        ]"#;

        let plan = parse_explain_json(sample).expect("parse explain");
        assert_eq!(plan.planning_time_ms, Some(0.15));
        assert_eq!(plan.execution_time_ms, Some(0.45));
        let flat = plan.root.flatten();
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].0, 0);
        assert_eq!(flat[0].1.node_type, "Limit");
        assert_eq!(flat[1].0, 1);
        assert!(flat[1].1.is_seq_scan());
        assert!(flat[1].1.has_large_row_estimate_error());
    }
}
