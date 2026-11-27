# Metor CI

Metor CI Is a modern open-source CI system designed around a set of small minimal primitives. It is heavily inspired by Buildkite and Drone.

Unlike many other CI systems metor-ci attempts to build aeverything out of a set of small composable primitives. Everything revolves around the "job". Runners pick up jobs to excecute some work. Users submit jobs through various means. To draw an analaogy a Job is to metor-ci what a Pod is to k8s. It is the core primitve that everything else is built around. A core tenenat of metor-ci is that we should keep the core minimal, and than get more functionality by building new primitives atop. For instance in Github Actions you have a primitive called a "matrix" – there are no matrices in metor-ci, instead jobs can spawn other jobs. Similarly Github actions et-all introduce complex templating systems embedded deeply in their primitives. That does not exist in metor-ci, instead we expect users to use our API and CLI to declare jobs using high level programming languages like Python

## Primitives

### Jobs

The core primitive of metor CI is a job. A job is the highest level unit of execution in metor-ci. Each job contains a series of "tasks" that can be run in parallel. Jobs themselves can also spawn other jobs. Jobs are similar to those in Github Actions or Buildkite

```rust
struct Job {
    id: JobId
    name: String,
    tasks: Vec<Task>,
    state: JobState,
    depends_on: Vec<JobId>,
    queue: Option<QueueId>,
    runner_selector: RunnerSelector
}
```

### Tasks

A task is a single set of commands inside of a job. That might be something like `cargo build` or `git clone`. Just like jobs tasks can also form a DAG. They are defined as follows:

```rust
struct Task {
    id: TaskId,
    name: String,
    env_vars: HashMap<String, String>,
    cmds: Vec<String>,
    depends_on: Vec<TaskId>
    state: TaskState,
}
```

Unlike Jobs, tasks can not spawn other tasks. The set of tasks is fixed at the creation of Jobs. Taks that belong to the same job, are all guarnteed to run in the same environment by the same runner.

When a task is finished it will set its TaskState to completed. In completed you can store an arbitrary list of artifacts that will be displayed in the UI.

### Runners

Runners are processes that listen for new jobs, and execute them. The simplest runner would just spawn each task in order. A more complex runnner might pick up jobs, and then spawn them somewhere like a VM or K8s cluster. 

```rust
struct Runner {
    id: RunnerId,
    name: String,
    metadata: HashMap<String, String>
}
```

Runners have metadata associated with them that is loosely typed, but with some well-known fields. Like "os", "core_count", and "memory". 

Runners determine which jobs are a fit using the runner selector predicate.

```rust
enum RunnerSelector {
  Exact { key: String, value: String },
  Contains { key: String, value: String },
  Any(Vec<RunnerSelector>),
  All(Vec<RunnerSelector>),
}
```

> These next two primitives are examples of a pattern common in metor-ci: some other primitive spawning jobs. Conceptually these are very similar to k8s controllers. Their whole goal is to spawn other jobs. These are examples of first class controllers, but users can and should create their own atop metor-ci.

### Webhooks

Sometimes we want an external service to spawn Jobs, but we don't get to define how they send us information. For that we can define a webhook.

```rust
struct Webhook {
    id: WebhookId,
    name: String,
    job: Job,
    body_format: BodyFormat
}
enum BodyFormat {
   JSON,
   FormEncoded 
}
```

In the Job you can access the parsed body and URL params through minijinja templates.

### Queues
Sometimes you want to have multiple jobs that all interact with some shared resource, maybe that is a specific piece of hardware or a server. To do that you submit jobs into a "queue". Queues pop off one job at a time, and wait till


## API

metor-ci uses a REST API for most of its interactions. The API backend will be written in Rust using Axum, and use Postgres for storage. 

### Schema

Broadly we will try to use only a few tables to store data, and will use Postgres' JSONB to store data. To start we will use a single tabled called "objects" that will store all our primitives. If in the future this becomes bad for performance we can split it into multiple tables easily
 
#### Object

Almost all primitives will fit into the object table. Jobs, webhooks, and runnners are all objects

| Column | Type |
|---------------|
| id | bigint (usize) |
| type | ObjectType (enum) |
| name | text (string) |
| payload | JSONB |

### Pub / sub
 
 All objects have their own NOTIFY and LISTEN queues. The goal is to let downstream consumers, like runners, listen for changes. Generally events will be pushed in the following format:
 ```rust
 enum Event<T: Object> {
     Create { payload: T},
     Update { payload: T},
     Delete { id: T::ID }
 }
 ```

### General API format

Generally every object will be interacted with via CRUD operations with the following url format: `/api/v{api_version_num}/{object_type}/{id?}`. Then standard CRUD conventions follow: POST for creating, PUT for updating, GET for getting, DELETE for deleting, etc. You can also watch an object or a list of objects using `/api/v{api_version_num}/{object_type}/{id?}/watch`, this will spawn a new WebSocket that will show all the events that have happend to that object.

### Model Layout

In Rust each object will have a type that lives in a schema module. Those types will have CRUD methods on them that actually interact with the database. Generally it is expected that these methods will do slightly more than just the the raw SQL operation. For instance, when finishing a Job, the job `update` handler will check if there is a queue assoicated with it, and call out to the queue function to create the next job. All operations in a single operation shall take place in transactions, and should not reach out to any external services other than the DB.

### Authn and Authz

Authz and Authn will be handled with [Biscuits](https://docs.rs/biscuit-auth/latest/biscuit_auth/). 

To ease development the CLI will have the ability to generate biscuits key pairs and grant authorization tokens for various resources

## CLI

A first class component of metor-ci is the CLI. We take inspiration from the K8s CLI, and the Rex CLI. The goal of the CLI is to let you interact with the API in a simple beautiful manor. Stylistically the CLI takes inspiration from charmbracelets bubblegum CLIs

The CLI outputs all data in three formats:
1. Pretty - this is the bubblegum style format
3. Raw - This is a minimal format designed to just give you whatever output with no styling 
2. JSON

The CLI should support all of the CRUD operations available to the API

In addition, the CLI should have some convinence methods for createing new jobs and other objects, that accept the most common arguments in a good form. This will be outlined in more detail in a deeper design doc.

### GUI

We will use gpui_web for the GUI, pulling out shared primitives from metor-panel into new crate called metor-gpui (see plans 06–08). The GUI should feature a broadly similar layout to Buildkite, including a graph view of jobs and tasks.


### Binary

metor-ci should be disributed as a single binary that acts as the CLI, runner, and API server depending on the configuration. Configuration shall be done using toml and serde, with the different roles of the binary being configured as differnet top-level blocks in the config
