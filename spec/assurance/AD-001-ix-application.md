---
id: AD-001
title: "IX application architecture"
type: ArchitectureDescription
status: proposed
owner: "IX CLI architecture"
system: "Agent IX CLI"
relationships:
  - target: "ix://agent-ix/ix-cli/spec/architecture/ADR-001"
    type: references
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-047"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-050"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-051"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-052"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-053"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-054"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/local/FR-055"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/elements/FR-056"
    type: realizes
  - target: "ix://agent-ix/ix-cli/spec/functional/host/FR-057"
    type: realizes
---

# IX application architecture

## System Boundary

IX is one local CLI product. It composes operator commands, installed tools, and declarative contributions into one command tree. Operators choose a config root, environment, deployment target, and applicable grants. Module authors use the language-independent module contract, directly or through a compatible SDK when one is available to them. IX orchestrates kind, Kubernetes, Helm, Git, package managers, registries, Cloudflare, OS credentials, and optional auth and flow providers. Those systems own their own resource semantics and availability. The public TypeScript entrypoint is the migration reference at `091ba35`; [the executable replay fixtures](../../docs/compatibility.md) define what shipped. [ADR-001](../architecture/ADR-001-rust-ix-host.md) defines the first Rust host. This description extends it across the full application.

A standard installation contains the built-in local cluster, deployment, local identity, tunnel, element, config, secrets, and management commands. Service-device login and flow activate explicitly. The same host enforces provider boundaries whether it runs from a Cargo install, native archive, or side-by-side npm candidate. Quoin and Quire can be represented by fixture commands exercising generic external-tool contracts. Their actual repositories, channels, and installed configuration are outside this migration.

## Views

Each view assigns a single owner to shared types and state, and defines the point where the invoking command can begin side effects.

### Repository and crate dependencies

Arrows point from a consumer to its dependency. Crate names are proposed ownership boundaries. An implementation can start with private modules and extract a crate when another compilation unit needs the boundary.

| Consumer | Dependency and purpose |
|---|---|
| `ix` binary in public `ix-cli` | `ix-host` exposes the composition entrypoint used by the binary and in-process integration tests. The entrypoint builds one registry from native routes, protected optional reservations, and admitted module contributions. It chooses render mode and assembles adapters. |
| `ix-host` | Uses `ix-cli-kit` for version provenance, typed outcomes, canonical JSON, streams, and supported update delegation. Uses `ix-ui` and `ix-telemetry` for output and events, `ix-config` and `ix-secrets` for state, and the domain entrypoints below. |
| `ix-config` | Owns per-namespace YAML, settings roots, precedence and YAML lock conventions. It has no route or UI dependency. |
| `ix-secrets` | Owns credential references, keyring adaptation and age storage. It depends on kit credential primitives and an established age implementation. The host supplies its roots and binds exact private catalog lookups. See [the secrets crate design](./AD-002-ix-secrets.md). |
| `ix-ui`, `ix-telemetry` | Reusable libraries in the public workspace. UI consumes semantic report data and caller-owned I/O. Telemetry consumes allowlisted operation identifiers and a sink, and never sees argv or provider replies. Their dependencies are kit and their own focused rendering or transport libraries. |
| `ix-local` | Owns cluster lifecycle, typed deployable normalization, plan generation, local identity and tunnel policy. Its controllers invoke narrow kind, OCI, Kubernetes, Helm and identity ports. Concrete adapters stay with their protocols. Deployment and identity do not import the host or the marketplace. |
| `ix-marketplace` | Uses `ix-module` to read manifests and wire frames. Owns sources, precedence, trust, staging, receipts, activation, grant checks and executable supervision in the public application. It converts admitted declarations into host route records and normalized deployment/template inputs. It does not change cluster or project state. |
| `ix-elements` | Consumes resolved template input via a narrow interface. Owns scaffold validation, staging, Git initialization and optional publication. The same entrypoint handles legacy elements and versioned module repository templates. |
| First-party service-auth and flow packages | Service login uses host-session and secret interfaces and the established device engine contract. Flow uses the pinned `ix-flow` program of its module. Both can contribute to the host registry without becoming required dependencies of native local commands. |
| `agent-ix/ix-module` | Owns the Rust module contract, including the v1 manifest, wire types, validation, schemas and conformance fixtures. The contract made available to public consumers must resolve without host, controller, terminal or private dependencies. |
| Author SDK and tooling | Use the canonical contract to produce manifests and implement the executable protocol. The SDK can produce modules without linking a host or terminal library. SDK distribution and source availability are separate decisions. |
| External module or repository template | Implements the versioned contract directly or uses an available compatible SDK. Interaction with IX uses admitted manifest data and the executable boundary. |

The public `ix-cli-kit` remains a leaf foundation with no dependency on this product. `ix-cli-core` and `ix-ui-cli` are pinned compatibility references for the archived npm host. The maintained workspace uses the Rust host, kit and UI. Rust uses the frozen baseline formats and fixtures. Existing chart, identity and flow specifications own service and protocol internals. The host owns only their invocation, inputs, refusal and recovery at the CLI boundary.

### Process and host composition

An `Invocation` contains native arguments, cwd, selected config root, output mode and cancellation. The host resolves its effective `RouteId` once. `up`, `down` and `list` map to the same command and options as their canonical routes. Help, version and completion read a static registry snapshot. An active third-party route can contribute static argument help without executing code. Missing optional provider routes have an explicit unavailable result. Built-ins have one typed input and result. CLI-specific parsers, terminal I/O, and process setup remain at composition boundaries.

`Parsed → Bound → Preflighted → Executing → Reported` is the successful path. Validation, an unavailable capability, or missing auth stops before the owning controller's mutation phase. A partial deployment may still produce a complete summary through the kit outcome that carries payload. Other failures retain their explicit causes, stable code and applicable legacy exit. Process bridges use native argv for passthrough and versioned frames for SDK mode. Each structured invocation owns its child group or job, bounded pipes, completion deadline and cleanup. See [FR-047](../functional/host/FR-047-rust-host-contract.md). The dispatch contract on AGE-2337 and terminal lifecycle contract on AGE-2338 retain FR-049 and FR-048 respectively.

### Data and trust model

| Domain value | Authority and invariant |
|---|---|
| `ConfigRoot`, `NamespaceId`, `ConfigSnapshot` | Settings owns validated scope and legacy per-namespace formats. A command sees an immutable resolved snapshot with per-field origin. Mutating commands reread and validate within the writer lock before atomic publication. |
| `SecretId`, `CredentialSource`, `SecretRef` | `ix-secrets` owns qualification, permissions and per-invocation backend choice. A reference and provenance may cross an application port. Secret bytes are exposed only to the authorized operation. Rust and npm can read shared age state. npm owns shared age writes until the operator's [takeover](../functional/host/FR-204-take-over-shared-state.md). |
| `CatalogSourceId`, `PublisherId`, `ModuleId`, `ArtifactDigest` | Source, publisher, qualified module identity and artifact are distinct. HTTPS or Git transport supplies transport identity. Host policy binds a source to the allowed publisher and approved digest or verified index evidence. The manifest cannot assert its own trust. |
| `InstallScope`, `ResolutionLock`, `InstallReceipt`, `ActivationId` | Marketplace owns resolution, exact artifact receipt and active generation. User scope and approved project scope have separate locks and storage keys. A lock requests artifacts. Only a matching receipt and active generation authorize a route. |
| `OperationGrant`, `ServiceAudience`, `RouteBinding`, `ReceiptLease` | Host binds exact activation, source, publisher, module, command, action, referenced credential and audience. A fresh activation requires fresh grants. The artifact pin retains immutable bytes for the invocation and grants no authority. A short authorization lease orders each operation start against lifecycle changes. Every broker request rechecks the current activation and exact grant before secret lookup and holds that lease through dispatch. Revocation can commit while the child remains alive. Code executes with the operator's OS account rights. |
| `ClusterTarget`, `KubeContext`, `ReleaseKey`, `DeploymentPlan` | `ix-local` owns typed targeting and plan policy. A release is identified by a cluster, namespace and Helm release name. kind, Kubernetes and Helm remain authoritative for observed state. A cached or journaled plan is evidence of intent only. |
| `IdentityTenant`, `OperatorKubeconfig`, `ServiceHost`, `TokenMetadata` | Local identity uses cluster, tenant and operation-scoped credential context. Service login uses a separate host audience with access and refresh values in the secret backend. Status exposes only metadata. |
| `ExposureIntent`, `TemplateRef`, `ProfileRef` | The tunnel controller owns durable exposure and removal intent by full `ReleaseKey`. A template is source plus pinned revision. Marketplace-backed templates, servers and profiles reach explicit consumers through the same typed contribution reference and receipt lease. |
| `TelemetryConsent`, `OperationEvent`, `ReleaseCandidate` | Operator-controlled consent gates a typed event sink. The build pipeline owns candidate identity, platform digest and source provenance. A candidate records the exact source revisions and lockfile, not the live state of the operator's install. |

Every public Rust interface has one type owner and documented invariants. IDs, namespaces, admitted paths and references use distinct types and fallible constructors. Routing and persistence distinguish absence, malformed input, refusal, unavailable prerequisites and execution failure. Each crate that exposes errors defines a stable copyable code and a `thiserror` envelope. Public compatibility enums follow Rust Style extensibility guidance. Use strict deserialization, checked numeric conversions, bounded I/O and owned cancellation. A typed wire message never carries credentials. Capture secret inputs through credential references or protected input paths. Broader command arrays, untyped maps and UI display models are not authority at storage or execution boundaries.

### Cross-component lifecycle and recovery

[AD-004](./AD-004-application-lifecycles.md) owns the states, transitions and events of each lifecycle. This table owns the authority of each operation.

| Operation | Authority and transitions |
|---|---|
| Config and credentials | Resolve the selected root, read/validate a snapshot and bind field provenance. Edits stage under the existing writer lock and replace atomically. A failed strict edit reports a repair path and retains old bytes. System keyring and age failures are typed. Before a takeover, writes to shared age storage are refused by Rust even after automatic fallback. |
| Catalog and module install | `Discovered → Resolved → Verified → Admitted → Installed → Active`. Search can return cached metadata, which grants no activation rights. The resolver selects concrete versions, platform and digests without executing code. The marketplace verifies artifact bytes and stages the content for manifest admission. Receipts commit independently of activation and pin exact dependency receipts. Activation publishes all contributions of a module under one activation ID. A surviving publication intent blocks affected operations until recovery verifies the authoritative reference's durability. Rollback creates a new activation after revalidation. Artifact trust revocation denies subsequent launches and broker requests. The [module lifecycle requirements](../functional/modules/index.md) define the guards, transitions and recovery rules. |
| Cluster bootstrap and lifecycle | Observe kind and Kubernetes for the cluster states of AD-004. Preflight providers, create or resume owned resources, await API readiness and converge namespaces, mounts, registry, certificates and default releases. Initialize local identity only on the selected bootstrap path. Retry observes actual resources and resumes missing stages. Pause and resume retain volumes and workloads. Teardown verifies target and confirmation before mutation. |
| App deployment | Normalize a `Deployable` from source, OCI or an admitted marketplace server. `Resolve → Validate → Plan → Apply → Observe → Summarize`. A plan carries ordered actions, exact source references and credential requirements. Dry run ends before apply. Apply is idempotent per observed release, and rollout reports per-service or per-workload state. Retrying converges from live Helm/Kubernetes state and retains previous successful releases. |
| Local identity and tunnel | Local seed uses bootstrap authority only for documented setup or recovery. Operator administration resolves scoped access before any call. Tunnel mutation uses an exact release and hostname. Expose records intent after Helm success. Unexpose records durable removal and clears any matching shared legacy entry before Helm. An unresolved legacy name refuses unexpose before Helm even when Rust has never adopted the intent. Restarts resolve pending removal before any publish for the same release. |
| Elements and profiles | Resolve a trusted pinned template, stage in an isolated directory, validate, publish the project destination and optionally perform Git/publish steps. A profile or bundle install validates and records pinned references. The deployment planner reads profile defaults only for explicit application during local operations. |
| Distribution and update | Resolve current install owner from package evidence. Manual and check-only outcomes make no install changes. A supported owner invokes its manager for the same product/root. Native candidate validation precedes any publication decision. A candidate reads the state of every earlier release. A switch is refused when its target does not declare the state formats of the active binary. |

### Offline behavior

Help, version, static completion, file/keyring diagnosis and local observation make no remote discovery calls by default. The global offline policy reaches all host adapters. Search and discovery use validated cached records with age and provenance. Explicit refresh or a missing artifact returns a cache-miss or offline diagnostic. The registry, Git, auth, exporter and update adapters make zero remote calls in this mode. Kubernetes or kind calls targeting a confirmed local environment may operate. Remote kubeconfig and network-dependent tunnel, hosted-login or publish operations fail preflight when they require connectivity. An offline deploy can use admitted local source and already-available pinned artifacts. The planner returns missing prerequisites together before execution. An external executable without an offline provider contract is unavailable in this mode. An executable that runs retains the OS permissions described in the trust model. Cached metadata never upgrades trust or substitutes for missing bytes.

### In-flight implementation conformance

| Lane | Readback and integration action |
|---|---|
| [AGE-2337](https://linear.app/agent-ix/issue/AGE-2337) host | Its typed dispatch covers native argv, disabled reserved providers and the removed cluster-up spelling. Keep these semantics. The [dispatch lifecycle](../functional/host/FR-049-host-dispatch-lifecycle.md) binds each executable route to provider ownership, an artifact lease, the effective root and an environment policy, with process-tree supervision and active static help. The marketplace installer supplies the production bindings. The manual update placeholder is the unsupported-owner path. AGE-2348 must add verified Cargo routing. Move reusable composition behind the single host entrypoint as domains are wired. |
| [AGE-2338](https://linear.app/agent-ix/issue/AGE-2338) UI | Its borrowed render inputs, terminal capabilities, progress session and raw-mode guard fit the reusable UI boundary. Connect the host to a single stderr terminal owner and serialize live redraw, prompts and diagnostics there. Keep caller-owned output writers and one stream/color decision from the kit. Prove terminal cleanup across interrupt and module shutdown at the assembled boundary. The host workspace owns the shared Cargo resolution when the crate joins it. |
| [AGE-2342](https://linear.app/agent-ix/issue/AGE-2342) manifest | Read-only admission binds a verified artifact identity and checks declaration/namespace shape, which fits the module boundary. Host policy remains the authoritative reserved route list. Check that list against manifest admission so new management roots cannot drift. A resolved path returned by admission must be paired with a verified receipt lease at dispatch. Keep admission conformance independent of credentials and transport. Consume the validator and schema from the same locked `ix-module` revision. |

## Decisions

The public dependency graph governs source access. The release rules apply to every packaging channel.

### Repository visibility and source availability

[AGE-2366](https://linear.app/agent-ix/issue/AGE-2366) designates `agent-ix/ix-module` as the provider of the public Rust plugin contract. It owns the v1 manifest and admission contract and the structured executable protocol. The public `ix-cli` workspace locks one public revision for the standard host and its conformance checks. That revision and its dependencies resolve without credentials. Contract changes land in `ix-module` before the host updates its lock.

The SDK repository remains private and is outside the public dependency graph. Before moving the contract lock, verify unauthenticated access to the new revision and its dependencies, and record source approval and contribution rights for that revision. SDK availability is independent of contract access. Keep the public Cargo workspace, lockfile and conformance fixtures free of private dependencies, including dependencies behind disabled features. A fixture executable can implement the public wire contract directly.

### Release and operational tradeoffs

Keep one product composition and status contract, with optional features expressed as admitted providers. Pin executable and data compatibility independently using manifest and protocol versions. This costs an explicit adaptation from SDK declarations to domain-specific plan types, and lets chart, template and identity providers accept stable inputs without importing repository, trust or CLI state.

The release owner records the approved source-availability decision for the exact distributable and its incorporated dependencies before any public Rust release. A full candidate built with private source remains private pending that decision. Verify AGPL-3.0-or-later metadata, provenance and corresponding-source availability under the release process. Make archive and npm candidates from identical per-platform bytes. During coexistence install the candidate into a distinct path/test prefix and leave the npm reference available. Publication, default-entrypoint cutover and downstream changes require their own decisions.

## Risks

| Risk | Owner and checkpoint |
|---|---|
| The locked contract revision or one of its dependencies requires credentials. | The module contract owner provides the approved public revision. The IX integration owner verifies clean resolution and conformance in IT-004 before claiming a full public build. The release owner records corresponding-source availability before publication. |
| The legacy age writer bypasses Rust's lock. | AGE-2340 proves write refusal on shared paths, isolation after import, and no legacy modification before native candidate approval. |
| Receipt or provider replacement races with a running command. | AGE-2363 and AGE-2343 owners verify immutable artifact and scope leases before real executable registration. |
| Cross-resource Kubernetes or identity operations can fail after a commit. | AGE-2349, AGE-2351, AGE-2353 and AGE-2354 owners prove observation-led retry and preserve completed resources during isolated integration testing. |
| Golden output masks actual child, terminal, or deployment effects. | AGE-2360 owns binary, PTY and isolated cluster evidence in addition to snapshots. AGE-2361 checks candidate parity by byte identity. |

## Implementation ownership

The table traces the five project inventories to the owning behavior and evidence. Detailed test evidence carries the listed acceptance criteria in trace tags. These mappings describe planned evidence; [AGE-2360](https://linear.app/agent-ix/issue/AGE-2360) records the actual result and exceptions.

| Ticket | Contract and targeted evidence |
|---|---|
| [AGE-2335](https://linear.app/agent-ix/issue/AGE-2335) Parity baseline | FR-047-AC-1, FR-047-AC-14. Pinned npm executable, argv fixtures and classified deviations consumed by IT-001 and IT-003. |
| [AGE-2336](https://linear.app/agent-ix/issue/AGE-2336) Migration decisions | ADR-001 and FR-047. Foundation, config, credential and outcome ownership verified across IT-001 and IT-002. |
| [AGE-2337](https://linear.app/agent-ix/issue/AGE-2337) Rust bootstrap | FR-049 and FR-050-AC-1/2. Native dispatch, alias, reserved-route and inactive-provider replay in IT-001. |
| [AGE-2338](https://linear.app/agent-ix/issue/AGE-2338) Terminal | FR-048 and FR-051-AC-4. Rendering snapshots, PTY raw/cursor cleanup and piped replay in IT-001. |
| [AGE-2339](https://linear.app/agent-ix/issue/AGE-2339) Config | FR-051-AC-1/2. Path, precedence, strict unknown-key refusal and legacy lock evidence in IT-001. |
| [AGE-2340](https://linear.app/agent-ix/issue/AGE-2340) Secrets | [Credential requirements](../functional/secrets/index.md). Keyring parity, controlled shared-write refusal and isolated import in [IT-001](../integration/IT-001-host-and-state-coexistence.md), plus native command and source-bound catalog tests. |
| [AGE-2341](https://linear.app/agent-ix/issue/AGE-2341) Telemetry | FR-051-AC-5. Consent provenance, revocation, offline and exporter failure in IT-001. |
| [AGE-2342](https://linear.app/agent-ix/issue/AGE-2342) Manifest v1 | FR-047-AC-7, FR-050-AC-4/5. Canonical schema and admission against verified fixtures in IT-002. |
| [AGE-2343](https://linear.app/agent-ix/issue/AGE-2343) Executable protocol and SDK | FR-047-AC-8/9, FR-052-AC-4/6. The protocol comes from `ix-module`. Binary argv, protocol, operation scope, live-child revocation and process cleanup are exercised in IT-002. SDK availability is decided separately. |
| [AGE-2344](https://linear.app/agent-ix/issue/AGE-2344) Catalogs | FR-052-AC-1/2. Provenance, ambiguity, trusted index and offline cache in IT-002. |
| [AGE-2345](https://linear.app/agent-ix/issue/AGE-2345) Resolution | FR-052-AC-1/2/3. Deterministic scoped locks, pins, cycles and approval policy in IT-002. |
| [AGE-2346](https://linear.app/agent-ix/issue/AGE-2346) Installer | [Module lifecycle requirements](../functional/modules/index.md) and FR-052-AC-3/5. Fault injection around commit, explicit link, uninstall, rollback and trust revocation in [IT-002](../integration/IT-002-module-lifecycle-and-contributions.md). |
| [AGE-2347](https://linear.app/agent-ix/issue/AGE-2347) Authoring | [Module authoring requirements](../functional/authoring/index.md) and FR-052-AC-5. Round-trip an author fixture executable and a declarative server in IT-002. The declarative module carries a repository template reference. AGE-2355 owns repository creation from a template. |
| [AGE-2348](https://linear.app/agent-ix/issue/AGE-2348) Update and doctor | FR-057-AC-1, FR-047-AC-13 and [FR-139 through FR-143](../functional/host/index.md). Ownership, policy, cached notices, restore and dependency diagnostics in the trace-tagged tests of `crates/ix/tests/installation.rs` and `crates/ix/src/update`. Native candidates, update ownership and rollback in [IT-004](../integration/IT-004-native-candidate-and-update.md). |
| [AGE-2349](https://linear.app/agent-ix/issue/AGE-2349) Cluster | [FR-053](../functional/local/FR-053-cluster-lifecycle.md) and FR-065 through FR-071, verified with synthetic providers. Bootstrap controller, recovery, start/stop, certificates, mounts, status and destructive confirmation. |
| [AGE-2350](https://linear.app/agent-ix/issue/AGE-2350) Server discovery | FR-054-AC-1. GHCR and admitted server normalization, TTL, refresh, namespace and offline in IT-003. |
| [AGE-2351](https://linear.app/agent-ix/issue/AGE-2351) Planner and Helm | FR-054-AC-2/3/5/6. Source and image, plan/diff/dry-run, chart ordering, site values and mutation guards. Native init with the default releases and the forced credential prompt, using the live provider from AGE-2352. |
| [AGE-2352](https://linear.app/agent-ix/issue/AGE-2352) Local operations | FR-054-AC-3/4 and FR-160 through FR-162. Alias replay, bounded concurrency, restart, rollout and halt-all. Supplies the live release provider consumed by FR-054-AC-5/6 and FR-055-AC-6. |
| [AGE-2353](https://linear.app/agent-ix/issue/AGE-2353) Local identity | FR-055-AC-1/2/6. Scoped operator authority, user and tenant operations, credential hygiene and recovery. Native init with the dedicated identity release and administrator seed, using the live provider from AGE-2352. |
| [AGE-2354](https://linear.app/agent-ix/issue/AGE-2354) Ingress and tunnel | FR-055-AC-3/4/5/7. LAN/tunnel projections, scoped intent, Rust recovery, npm restart after Rust unexpose and tunnel reconciliation on native cluster start. |
| [AGE-2355](https://linear.app/agent-ix/issue/AGE-2355) Elements | FR-056-AC-1. Legacy tap inputs and a pinned repository/template scaffold in IT-002. |
| [AGE-2356](https://linear.app/agent-ix/issue/AGE-2356) Profiles and bundles | FR-056-AC-2. Pinned dependency resolution, operator overrides and explicit deploy in IT-002 and IT-003. |
| [AGE-2357](https://linear.app/agent-ix/issue/AGE-2357) Optional auth | FR-056-AC-3 and [FR-170 through FR-172](../functional/optional/index.md). Device approvals, expiry, failed persistence and host-local logout in IT-002, with a synthetic service. |
| [AGE-2358](https://linear.app/agent-ix/issue/AGE-2358) Optional flow | FR-056-AC-4, FR-170 and [FR-173](../functional/optional/FR-173-run-ix-flow-from-its-module.md). Admitted executable help, native argv, explicit activation and child status in IT-002, with a fixture executable. |
| [AGE-2359](https://linear.app/agent-ix/issue/AGE-2359) Invariants | FR-052-AC-1/3 and the [module lifecycle verification cases](../functional/modules/index.md#verification). Property checks for scope and ordering and bounded activation, interruption and rollback proofs with recorded assumptions. |
| [AGE-2360](https://linear.app/agent-ix/issue/AGE-2360) Parity suites | FR-057-AC-3. IT-001 through IT-004, including the live two-cluster run of [IT-003](../integration/IT-003-local-environment-lifecycle.md) for AGE-2349 through AGE-2354. Mismatch dispositions and startup measurements, including synthetic Quoin-like and Quire-like executable fixtures. |
| [AGE-2361](https://linear.app/agent-ix/issue/AGE-2361) Native RC | FR-057-AC-2/4. Native/npm byte identity, clean install, selected inventory, rollback and provenance in IT-004. |
| [AGE-2362](https://linear.app/agent-ix/issue/AGE-2362) Module repository foundation | Inspect `ix-module` license metadata, CLA and repository scaffold. |
| [AGE-2363](https://linear.app/agent-ix/issue/AGE-2363) Lifecycle design | [FR-060 through FR-064](../functional/modules/index.md). Scope, verification, activation, recovery and lease contracts consumed by AGE-2346, AGE-2359 and [IT-002](../integration/IT-002-module-lifecycle-and-contributions.md). |
| [AGE-2364](https://linear.app/agent-ix/issue/AGE-2364) Engineering practices | AD-001 Rust boundary rules and FR-050-AC-5. Inspect repo guidance for Specify, Rust Style, typed contracts, failure transitions and tagged verification. |
| [AGE-2365](https://linear.app/agent-ix/issue/AGE-2365) System architecture | AD-001 and FR-050–FR-057. Independent architecture review and cross-lane contract comparison before implementation claims are accepted. |
| [AGE-2366](https://linear.app/agent-ix/issue/AGE-2366) Public module contract | AD-001, ADR-001 and FR-050-AC-3/4/5. `ix-module` owns the contract and IX owns the lock and integration evidence in IT-004. |
