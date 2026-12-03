//! Declarative plans bind names and versions to host-registered Rust code.

use crate::{
    CompiledGraph, END, GraphError, NodeError, NodeResult, START, State, StateGraph,
    graph::state_graph::{CleanupHandler, NodeHandler},
    runtime::{NodeContext, NodePolicy, RunPolicy},
    validation::{OutputContract, OutputValidator, bind_schema, digest_json},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    sync::Arc,
};

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct BindingRef {
    pub id: String,
    pub version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphPlan {
    pub schema_version: u32,
    pub id: String,
    pub revision: u32,
    pub state_schema: BindingRef,
    pub entry: String,
    pub nodes: Vec<PlanNode>,
    #[serde(default)]
    #[schemars(schema_with = "edge_schema")]
    pub edges: Vec<(String, String)>,
    #[serde(default)]
    pub joins: Vec<PlanJoin>,
    #[serde(default)]
    pub routes: Vec<PlanRoute>,
    #[serde(default)]
    pub exports: BTreeMap<String, ExportPort>,
    #[serde(default = "default_steps")]
    pub max_steps: usize,
    #[serde(default)]
    pub run_policy: RunPolicy,
}

fn default_steps() -> usize {
    1000
}

fn edge_schema(_: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    // Homogeneous pairs preserve arity under both Draft 7 and 2020-12.
    serde_json::from_value(json!({"type":"array","items":{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":2}})).expect("valid edge-pair schema")
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanNode {
    pub id: String,
    pub handler: Option<BindingRef>,
    pub subgraph: Option<Box<GraphPlan>>,
    /// A terminal, cleaned-up child failure is data for settled export consumers.
    #[serde(default, skip_serializing_if = "is_false")]
    pub settle_failure: bool,
    #[serde(default)]
    pub config: Value,
    pub output: Option<OutputContract>,
    #[serde(default)]
    pub validators: Vec<BindingRef>,
    pub cleanup: Option<BindingRef>,
    #[serde(default)]
    pub policy: NodePolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PlanDependency>,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanDependency {
    pub slot: String,
    pub source: String,
    pub port: String,
    pub mode: crate::store::exports::ExportMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanJoin {
    pub sources: Vec<String>,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanRoute {
    pub source: String,
    pub router: BindingRef,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub path_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportPort {
    pub node: String,
    #[serde(default)]
    pub pointer: String,
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
#[error("{code} at {path}: {message}")]
pub struct PlanError {
    pub code: String,
    pub path: String,
    pub message: String,
}

fn error(code: &str, path: impl Into<String>, message: impl Into<String>) -> PlanError {
    PlanError {
        code: code.into(),
        path: path.into(),
        message: message.into(),
    }
}

type Router<S> = Arc<dyn Fn(&S, &Value) -> String + Send + Sync>;

pub struct BindingRegistry<S: State> {
    build: String,
    handlers: BTreeMap<BindingRef, NodeHandler<S>>,
    routers: BTreeMap<BindingRef, Router<S>>,
    validators: BTreeMap<BindingRef, Arc<dyn OutputValidator>>,
    cleanup: BTreeMap<BindingRef, CleanupHandler>,
    schemas: BTreeMap<BindingRef, Value>,
}

impl<S: State + 'static> BindingRegistry<S> {
    pub fn new(build: impl Into<String>) -> Result<Self, PlanError> {
        let build = build.into();
        if build.is_empty() || build.len() > 512 {
            return Err(error(
                "INVALID_BUILD",
                "build",
                "An immutable executable build identity is required",
            ));
        }
        Ok(Self {
            build,
            handlers: BTreeMap::new(),
            routers: BTreeMap::new(),
            validators: BTreeMap::new(),
            cleanup: BTreeMap::new(),
            schemas: BTreeMap::new(),
        })
    }

    pub fn register_handler<F, Fut>(
        &mut self,
        id: &str,
        version: u32,
        handler: F,
    ) -> Result<&mut Self, PlanError>
    where
        F: Fn(S, NodeContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = NodeResult<S>> + Send + 'static,
    {
        insert(
            &mut self.handlers,
            id,
            version,
            NodeHandler::with_context(id, handler),
        )?;
        Ok(self)
    }

    pub fn register_router(
        &mut self,
        id: &str,
        version: u32,
        router: impl Fn(&S, &Value) -> String + Send + Sync + 'static,
    ) -> Result<&mut Self, PlanError> {
        insert(&mut self.routers, id, version, Arc::new(router))?;
        Ok(self)
    }

    pub fn register_validator(
        &mut self,
        id: &str,
        version: u32,
        validator: Arc<dyn OutputValidator>,
    ) -> Result<&mut Self, PlanError> {
        insert(&mut self.validators, id, version, validator)?;
        Ok(self)
    }

    pub fn register_cleanup<F, Fut>(
        &mut self,
        id: &str,
        version: u32,
        cleanup: F,
    ) -> Result<&mut Self, PlanError>
    where
        F: Fn(NodeContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), NodeError>> + Send + 'static,
    {
        insert(
            &mut self.cleanup,
            id,
            version,
            Arc::new(move |context| Box::pin(cleanup(context))),
        )?;
        Ok(self)
    }

    pub fn register_state_schema(
        &mut self,
        id: &str,
        version: u32,
        schema: Value,
    ) -> Result<&mut Self, PlanError> {
        bind_schema(&schema).map_err(|e| error("INVALID_SCHEMA", id, e.to_string()))?;
        insert(&mut self.schemas, id, version, schema)?;
        Ok(self)
    }
}

fn insert<T>(
    map: &mut BTreeMap<BindingRef, T>,
    id: &str,
    version: u32,
    value: T,
) -> Result<(), PlanError> {
    if id.is_empty() || version == 0 {
        return Err(error(
            "INVALID_BINDING",
            id,
            "A nonempty name and positive version are required",
        ));
    }
    let key = BindingRef {
        id: id.into(),
        version,
    };
    if map.contains_key(&key) {
        return Err(error(
            "DUPLICATE_BINDING",
            id,
            "Binding is already registered",
        ));
    }
    map.insert(key, value);
    Ok(())
}

impl GraphPlan {
    pub fn validate_and_bind<S: State + 'static>(
        &self,
        registry: &BindingRegistry<S>,
    ) -> Result<CompiledGraph<S>, PlanError> {
        self.bind(registry, 0)
    }

    fn bind<S: State + 'static>(
        &self,
        registry: &BindingRegistry<S>,
        depth: usize,
    ) -> Result<CompiledGraph<S>, PlanError> {
        if depth > 10 {
            return Err(error(
                "SUBGRAPH_DEPTH",
                &self.id,
                "Plan nesting exceeds ten subgraphs",
            ));
        }
        if self.schema_version != 1
            || self.id.is_empty()
            || self.revision == 0
            || self.max_steps == 0
        {
            return Err(error(
                "INVALID_PLAN",
                &self.id,
                "Unsupported schema version, empty identity or zero revision/step limit",
            ));
        }
        self.run_policy
            .validate()
            .map_err(|e| error("INVALID_POLICY", &self.id, e.to_string()))?;
        let schema = registry.schemas.get(&self.state_schema).ok_or_else(|| {
            error(
                "MISSING_SCHEMA",
                &self.state_schema.id,
                "State schema version is not registered",
            )
        })?;
        let mut names = HashSet::new();
        for node in &self.nodes {
            if node.id.is_empty()
                || node.id == START
                || node.id == END
                || !names.insert(node.id.clone())
            {
                return Err(error(
                    "INVALID_NODE",
                    &node.id,
                    "Node names must be nonempty, unique and not reserved",
                ));
            }
        }
        let require_node = |node: &str, allow_end: bool| -> Result<(), PlanError> {
            if names.contains(node) || (allow_end && node == END) {
                Ok(())
            } else {
                Err(error(
                    "UNKNOWN_NODE",
                    node,
                    "Plan references an undeclared node",
                ))
            }
        };
        require_node(&self.entry, false)?;
        let mut builder = StateGraph::<S>::new();
        let mut children = BTreeMap::new();
        for node in &self.nodes {
            node.policy
                .validate()
                .map_err(|e| error("INVALID_POLICY", &node.id, e.to_string()))?;
            if node.settle_failure
                && (node.subgraph.is_none()
                    || !self.nodes.iter().any(|consumer| {
                        consumer.dependencies.iter().any(|d| {
                            d.source == node.id
                                && d.mode == crate::store::exports::ExportMode::Settled
                        })
                    }))
            {
                return Err(error(
                    "INVALID_POLICY",
                    &node.id,
                    "settle_failure requires a subgraph with an explicit settled export consumer",
                ));
            }
            if node.subgraph.is_none() && !node.policy.reservations.is_empty() {
                return Err(error(
                    "INVALID_POLICY",
                    &node.id,
                    "Invocation reservations require a subgraph scope",
                ));
            }
            let mut handler = match (&node.handler, &node.subgraph) {
                (Some(binding), None) => {
                    registry.handlers.get(binding).cloned().ok_or_else(|| {
                        error(
                            "MISSING_HANDLER",
                            &node.id,
                            format!("{}@{} is not registered", binding.id, binding.version),
                        )
                    })?
                }
                (None, Some(plan)) => {
                    let child = plan.bind(registry, depth + 1)?;
                    children.insert(node.id.clone(), child.manifest.clone());
                    NodeHandler::with_subgraph(child)
                }
                _ => {
                    return Err(error(
                        "INVALID_NODE",
                        &node.id,
                        "Exactly one handler or subgraph is required",
                    ));
                }
            };
            handler.config = node.config.clone();
            handler.policy = node.policy.clone();
            handler.settle_failure = node.settle_failure;
            let mut slots = HashSet::new();
            for dependency in &node.dependencies {
                let source = self
                    .nodes
                    .iter()
                    .find(|source| source.id == dependency.source)
                    .and_then(|source| source.subgraph.as_ref())
                    .ok_or_else(|| {
                        error(
                            "INVALID_DEPENDENCY",
                            &node.id,
                            "Dependency source must be a declared subgraph",
                        )
                    })?;
                if dependency.source == node.id
                    || dependency.slot.is_empty()
                    || !slots.insert(&dependency.slot)
                    || !source.exports.contains_key(&dependency.port)
                {
                    return Err(error(
                        "INVALID_DEPENDENCY",
                        &node.id,
                        "Dependency needs a unique slot and a declared child export",
                    ));
                }
            }
            handler.dependencies = node.dependencies.clone();
            if let Some(contract) = &node.output {
                handler.validators.push(Arc::new(
                    contract
                        .clone()
                        .bind()
                        .map_err(|e| error("INVALID_CONTRACT", &node.id, e.to_string()))?,
                ));
            }
            for binding in &node.validators {
                handler
                    .validators
                    .push(registry.validators.get(binding).cloned().ok_or_else(|| {
                        error(
                            "MISSING_VALIDATOR",
                            &node.id,
                            format!("{}@{} is not registered", binding.id, binding.version),
                        )
                    })?);
            }
            if let Some(binding) = &node.cleanup {
                handler.cleanup =
                    Some(registry.cleanup.get(binding).cloned().ok_or_else(|| {
                        error(
                            "MISSING_CLEANUP",
                            &node.id,
                            format!("{}@{} is not registered", binding.id, binding.version),
                        )
                    })?);
            }
            builder.nodes.insert(node.id.clone(), handler);
        }
        for (source, target) in &self.edges {
            require_node(source, false)?;
            require_node(target, true)?;
            builder.add_edge(source, target);
        }
        if self.nodes.iter().any(|node| !node.dependencies.is_empty()) {
            let mut links = self
                .edges
                .iter()
                .map(|(from, to)| (from.as_str(), to.as_str()))
                .collect::<Vec<_>>();
            for node in &self.nodes {
                links.extend(
                    node.dependencies
                        .iter()
                        .map(|dependency| (dependency.source.as_str(), node.id.as_str())),
                );
            }
            for join in &self.joins {
                links.extend(
                    join.sources
                        .iter()
                        .map(|source| (source.as_str(), join.target.as_str())),
                );
            }
            for route in &self.routes {
                links.extend(
                    route
                        .path_map
                        .values()
                        .map(|target| (route.source.as_str(), target.as_str())),
                );
            }
            let mut incoming = self
                .nodes
                .iter()
                .map(|node| (node.id.as_str(), 0usize))
                .collect::<BTreeMap<_, _>>();
            let mut next = BTreeMap::<&str, Vec<&str>>::new();
            for (from, to) in links {
                require_node(from, false)?;
                require_node(to, true)?;
                if to == END {
                    continue;
                }
                *incoming.get_mut(to).unwrap() += 1;
                next.entry(from).or_default().push(to);
            }
            let mut ready = incoming
                .iter()
                .filter_map(|(&node, &count)| (count == 0).then_some(node))
                .collect::<std::collections::VecDeque<_>>();
            let mut count = 0;
            while let Some(node) = ready.pop_front() {
                count += 1;
                for target in next.get(node).into_iter().flatten() {
                    let degree = incoming.get_mut(target).unwrap();
                    *degree -= 1;
                    if *degree == 0 {
                        ready.push_back(target);
                    }
                }
            }
            if count != self.nodes.len() {
                return Err(error(
                    "DEPENDENCY_CYCLE",
                    &self.id,
                    "Declarative child dependencies require an acyclic invocation topology; use explicit activation subscriptions for loops",
                ));
            }
        }
        for join in &self.joins {
            require_node(&join.target, false)?;
            if join.sources.is_empty() {
                return Err(error(
                    "INVALID_JOIN",
                    &join.target,
                    "Join requires at least one source",
                ));
            }
            for source in &join.sources {
                require_node(source, false)?;
            }
            builder.add_waiting_edge(join.sources.clone(), &join.target);
        }
        for route in &self.routes {
            require_node(&route.source, false)?;
            for target in route.path_map.values() {
                require_node(target, true)?;
            }
            let router = registry
                .routers
                .get(&route.router)
                .cloned()
                .ok_or_else(|| {
                    error(
                        "MISSING_ROUTER",
                        &route.source,
                        "Router version is not registered",
                    )
                })?;
            let config = route.config.clone();
            builder.add_conditional_edges(
                &route.source,
                move |state| router(state, &config),
                route.path_map.clone().into_iter().collect(),
            );
        }
        for (name, port) in &self.exports {
            if name.is_empty() {
                return Err(error(
                    "INVALID_PORT",
                    &self.id,
                    "Exported port name is empty",
                ));
            }
            require_node(&port.node, false)?;
            OutputContract {
                pointer: port.pointer.clone(),
                schema: port.schema.clone(),
                ..Default::default()
            }
            .bind()
            .map_err(|e| error("INVALID_PORT", name, e.to_string()))?;
            builder
                .set_output_contract(
                    &port.node,
                    OutputContract {
                        pointer: port.pointer.clone(),
                        schema: port.schema.clone(),
                        ..Default::default()
                    },
                )
                .map_err(|e| error("INVALID_PORT", name, e.to_string()))?;
        }
        builder.set_entry_point(&self.entry);
        builder.set_max_steps(self.max_steps);
        let manifest =
            json!({"plan":self,"build":registry.build,"state_schema":schema,"children":children});
        let mut graph = builder.compile();
        graph.binding = Some(
            digest_json(&manifest).map_err(|e| error("FINGERPRINT", &self.id, e.to_string()))?,
        );
        graph.manifest = Some(manifest);
        graph.input_schema = Some(
            bind_schema(schema)
                .map_err(|e| error("INVALID_SCHEMA", &self.state_schema.id, e.to_string()))?,
        );
        graph.run_policy = Some(self.run_policy.clone());
        Ok(graph)
    }
}

impl From<PlanError> for GraphError {
    fn from(error: PlanError) -> Self {
        GraphError::ExecutionError(error.to_string())
    }
}
