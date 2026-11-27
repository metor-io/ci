# Exchange scenarios

Each `NN-name.json` is an ordered list of steps that a harness plays against a real server
(plan 03 drives its axum `Router` inside `#[sqlx::test]`). The matcher and step types live in
`metor_ci_types::api::fixtures::exchange` (feature `fixtures`). They use plain serde_json and don't
depend on any HTTP crate.

```json
[{ "note": "optional text",
   "request":  { "method": "PUT", "path": "/api/v1/jobs/$ref:job", "headers": { ... }, "body": { ... } },
   "response": { "status": 200, "headers": { ... }, "body": { ... } } }]
```

## Running a scenario

- Each file gets its own **fresh database**, and steps run in order. Captures (`$capture:x`)
  carry over from step to step within a file.
- Prepare each request with `step.request.resolve(&captures, |spec| mint(spec))`.
  `path` is the full path, including `/api/v1` and the query string. A missing `body` means
  no body. Send JSON bodies with `content-type: application/json`.
- Check each response with `step.response.check(status, &headers, &body, &mut captures)`.
  Header names must be lowercase. An empty body (204) is `Value::Null`. The check order is
  status, then body (which records captures), then the listed headers. A header can therefore
  refer to a value captured from the same body, such as `location: /api/v1/jobs/$ref:job`.

## Tokens

A request header value of the form `$token:<spec>` is replaced with `token(spec)`. Every
scenario puts it in `authorization`, so `token` must return the full `Bearer <biscuit>`.
Mint one token per spec and keep it for the whole file:

| spec | token |
|---|---|
| `admin` | `role("admin")` |
| `user` | `role("user")` |
| `runner:<name>` | `role("runner")`, `runner("<name>")`. Used as `runner:gpu-box-1` and `runner:gpu-box-2`. The runner object is created by the scenario's own `POST /runners`. |

A request without an `authorization` header must be sent without one, because it expects a 401.

## Placeholders

| In expected responses | Meaning |
|---|---|
| `"$any"` | any value, including `null` |
| `"$i64"` | a JSON integer that fits in i64 |
| `"$timestamp"` | an RFC 3339 string |
| `"$capture:x"` | records the value as `x`. Capturing `x` again with a different value fails. |
| `"$ref:x"` | must equal captured `x`. When the actual value is a string (a header), it is compared with `x`'s text. |
| `"…$ref:x…"` | `$ref:x` inside a longer string is replaced with `x`'s text, e.g. `"\"$ref:v1\""` for an ETag |

Objects match on the expected keys only, so extra keys in the actual value are allowed. Arrays
must have the same length and match item by item. Any other value must be exactly equal. A
mismatch error gives the JSON pointer, e.g. `at /tasks/1/state/state: expected "running", got "failed"`.

In requests, `"$ref:x"` is replaced with the captured value and keeps its JSON type (ids and
versions stay numbers). Inside a longer string, as in paths and `if-match`, it is replaced with
its text.

## Conventions

- Ids and versions are never hard-coded. They are captured (`$capture:job`, `$capture:v1`, ...),
  because sequence start values aren't part of the contract.
- Error `message`s are matched with `$any`. `code`, `name` and `details` (where §4 defines them)
  are exact.
- Request bodies leave out server-stamped timestamps (D28) and fields that keep their defaults,
  as the lenient `Put<T>` decoding allows.
