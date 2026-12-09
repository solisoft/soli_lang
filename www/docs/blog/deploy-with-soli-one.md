# Deploying a Soli App on a Soli One Cluster

[The soli-proxy post](/docs/blog/deploy-with-soli-proxy) puts an app on one
server. This one puts it on several, with
[Soli One](https://github.com/solisoft/one), the cluster manager written for the
Soli stack. You run one command from your laptop:

```bash
one deploy ./hello --name hello --domain hello.example.com --replicas 2 \
    -- soli serve . --port '$PORT'
```

The app's directory goes to the cluster, two machines run it, and the proxy on
every machine serves `hello.example.com`. When a machine dies, its copy is
started on another one.

This post goes from three bare machines to that command, then covers what a real
app needs next: configuration, secrets, a database, migrations, redeploys
without downtime, and getting back to the previous version. It ends with what
`one` does not do yet.

<figure style="margin:1.5rem auto;max-width:1024px;">
  <img src="/images/blog/deploy-with-soli-one.svg" width="1024" height="576" alt="one deploy on a laptop sends the app directory as a tar stream over SSH to rk-01, which stores it as a content-addressed artifact. The workload is declared in the cluster's replicated state with two replicas. The scheduler places it on rk-02 and rk-03, which fetch the artifact from rk-01, unpack it and run soli serve on a leased $PORT. hello.example.com is aliased to the workload, and the soli-proxy on each of the three nodes routes it to both instances." style="display:block;width:100%;height:auto;border-radius:12px;border:1px solid #30363d;background:#0b0d0f;">
  <figcaption style="text-align:center;color:#8b949e;font-size:0.875rem;margin-top:0.5rem;">The tree is stored once as an artifact, the scheduler picks the nodes, and every node's proxy routes the domain to both instances.</figcaption>
</figure>

What you need: three Rocky Linux 10 machines you can reach over SSH as root, a
DNS record for your domain pointing at them (or at a load balancer in front of
them), and `one` on your laptop: the `soli-one-cli` package, or the tarball from
the [installation page](https://one.solisoft.net/install). The machine names
below (`rk-01` to `rk-03`) are whatever `ssh` reaches, so an alias in
`~/.ssh/config` works.

## 1. Make the machines one cluster

```bash
export ONE_REPO_BASE=https://<your package channel>
one cluster form --cluster-id demo rk-01 rk-02 rk-03
```

On each machine this installs `soli-one` from the signed channel. It bootstraps
the certificate authority and keyring on `rk-01` and joins the other two with
single-use tokens. The first three machines become control nodes: they vote in
Raft and hold the cluster's state. The command ends by checking that the cluster
sees all three.

From now on, every command reaches the cluster through one machine over SSH:

```bash
export SOLI_ONE_HOST=rk-01
one nodes
```

## 2. Runtimes and proxies

```bash
one node install soli soli-proxy
one proxy enable
```

`one node install` puts the same packages on every alive node, one node at a
time, and stops at the first one where `dnf` fails. `one proxy enable`
configures soli-proxy on every node and gives each agent every proxy's address,
because the node holding the scheduler lease pushes the routing table to all of
them. Any node can then answer for any domain. It also tells each agent which
proxy is its own: that proxy runs the web apps placed on the node.

Add `solidb solikv` to the install line if your app uses them. Section 5 comes
back to that.

## 3. The app

`one` asks two things of an app. It must listen on the port it is given, and it
must not write into its own directory, because that directory is a read-only
artifact.

```soli
# config/routes.sl
get("/", "home#index", name: "root")
get("/health", "home#health")
```

```soli
# app/controllers/home_controller.sl
class HomeController < Controller
  # GET /
  def index
    # Set by soli-one on every workload: which machine answered.
    @node = getenv("ONE_NODE") ?? "a machine outside the cluster"
  end

  # GET /health
  def health
    {"status": 200, "headers": {"Content-Type": "text/plain"}, "body": "ok"}
  end
end
```

Each workload also gets `ONE_JOB`, `ONE_TENANT` and `ONE_ALLOC`, so a log line
can say where it came from.

## 4. Deploy

```bash
one deploy ./hello --name hello --domain hello.example.com --replicas 2 \
    -- soli serve . --port '$PORT'
```

```
→ ./hello ingested as artifact 117bbdc1f2c3
→ hello declared for the cluster, 2 replica(s)
→ placed on rk-03, rk-02
→ waiting for the proxy on each node to start it, see GET /health answer, and move traffic to it
  rk-02: live
  rk-03: live
→ every node's proxy serves hello 117bbdc1f2c3
→ hello.example.com routed to hello

hello is deployed. Any node's proxy serves it, over HTTPS (plain HTTP redirects):
  curl --resolve hello.example.com:443:<any node> https://hello.example.com/
```

The quotes around `'$PORT'` matter. Without them your shell expands the variable
on the laptop, where it is empty. With them, the proxy fills it in with the
port of the slot it starts the app in.

Four steps happen in that output:

1. **Ingest.** The directory travels to `rk-01` as a tar stream over the SSH
   connection `one` already uses, so no new port or credential is involved.
   `.git` and other version-control directories are left out: they are history,
   not the app, and two deploys of the same code should give the same artifact.
   The tree is split into content-addressed chunks, so a later deploy stores only
   what changed. On the Soli One codebase, a redeploy that touched one file
   stored 7.9 KB instead of 191 KB.
2. **Declare.** The workload goes into the cluster's replicated state with its
   command, its artifact, its replica count and its domain.
3. **Place.** The scheduler picks a node for each replica.
4. **Hand it to the proxies.** Because it has a domain, `hello` is a web app,
   and on each chosen node it is run by that node's soli-proxy, not by
   systemd. The agent fetches the artifact from whichever node holds it,
   fetching only the chunks it lacks and checking each against its hash. It
   links the tree into the proxy's sites directory as `hello.example.com`,
   with an `app.infos` written for it, and asks the proxy to deploy it. The
   proxy starts `soli serve` and waits for `GET /health` to answer before it
   sends it anything. That is why the app has a `/health` route.
5. **Route.** Once every node's proxy runs it, `hello.example.com` is routed
   to it across the cluster. A node that does not run `hello` passes the
   request to the proxy of one that does.

The app runs as a system user of its own, `one-hello`, in a systemd scope that
holds its memory and CPU. Check it through any node's proxy:

```bash
curl -H 'Host: hello.example.com' http://rk-01/
```

Plain HTTP answers with a redirect to HTTPS. Reload a few times and `@node`
alternates between `rk-02` and `rk-03`.

## 5. Configuration, secrets and a database

Configuration that is not secret goes in with `--env`, which you can repeat:

```bash
one deploy ./shop --name shop --domain shop.example.com --replicas 2 \
    --env SOLI_ENV=production --env SOLIDB_DATABASE=shop \
    -- soli serve . --port '$PORT'
```

Secrets do **not** go in `--env`: the environment of a process can be read
through `/proc/<pid>/environ` and `podman inspect`. Seal the secret into the
cluster once, from a file or standard input and never from an argument, then
name it at deploy:

```bash
one secret put stripe-key < stripe-key.txt
one deploy ./shop --name shop ... --secret stripe-key -- soli serve . --port '$PORT'
```

The app reads the secret from a file in `$CREDENTIALS_DIRECTORY`, the variable
systemd uses for the same thing. The file is mode 0400, owned by the app's user,
and readable by nobody else:

```soli
stripe_key = slurp(getenv("CREDENTIALS_DIRECTORY") + "/stripe-key").trim()
```

For the database, `one` runs SoliDB and SoliKV clusters itself. You write a spec
per datastore and apply it with `one datastore apply --spec db.toml
--everywhere`, as the [tutorial](https://one.solisoft.net/tutorial) shows.
`one datastore endpoints` then lists the addresses each cluster published, and
you pass them to the app with `--env SOLIDB_HOST=...`.

The app has one writable directory besides `/tmp`: `/var/lib/one-apps/<name>`,
in `$STATE_DIRECTORY`, which is kept across restarts and deploys. It belongs to one node and is not replicated, so
anything a user uploads belongs in the database, not there.

## 6. Migrations

`hello` has no database, so its deploy had no migration step. When the tree is
a Soli app with migrations in `db/migrations`, `one deploy` runs
`soli db:migrate up` before it declares anything. It runs once, not once per
replica, on the node `one` talks to. It runs in the new tree, with the same
environment, secrets, state directory and user as the app, so it reaches the
same database with the same credentials.

The deploy waits for it. If it fails, the deploy stops there and prints what the
migration said:

```
→ migrating: soli db:migrate up
Error: the migrations failed (exit 1), so nothing was deployed and the running
version is untouched.
error: column "total" of relation "orders" already exists
(journalctl -u one-exec-default-5f0c1e9a2b7d4c33.service on the node for all of it)
```

The version that was serving keeps serving. Fix the migration and deploy again.
`--no-migrate` skips the step, for a deploy you know changes no schema.

Migrations run *before* the deploy, while the old version still takes traffic.
So a migration has to suit both versions: add a column, deploy the code that
uses it, and drop the old column in a later deploy, not in the same one.

## 7. Redeploy, and going back

A redeploy is the same command with the same name:

```bash
one deploy ./hello --name hello --domain hello.example.com --replicas 2 \
    -- soli serve . --port '$PORT'
```

On each node the proxy starts the new version in its idle slot, next to the
one serving. It moves traffic only once the new slot answers its health path,
then drains the old slot for the requests it already accepted. `--health-path
/up` changes the path. If the new version never answers, that node keeps the
old one, and the deploy stops and says which node said what.

Going back is one command, for every node at once:

```bash
one rollback hello
```

Each node's proxy switches back to the release it kept, and `one rollback`
waits until all of them serve it, as a deploy does. A second rollback undoes
the first. Migrations are not undone: the earlier version runs against the
schema the later one left, so a migration that drops a column the old code
still reads makes the rollback the wrong tool.

Both slots run as the same user over the same `/var/lib/one-apps/hello`, so a
file one writes is readable by the other.

Without `--domain` there is no proxy involved: the workload is a systemd unit,
and a redeploy restarts its instances in place, with a short gap in service.

## What `one` does not do yet

- **Cluster workloads run on control nodes.** A worker does not yet act on what
  the cluster places, so a three-machine cluster is three control nodes, which
  is what `one cluster form` makes.
- **No artifact transfer between federated regions.** Inside one cluster that
  spans datacenters, an artifact crosses between them once, through a gateway
  node. Separate regions are separate clusters with separate keys, and each
  deploys its own copy of the tree.

The [Soli One documentation](https://one.solisoft.net/overview) labels every
feature as working today or not built yet. Every command in the
[tutorial](https://one.solisoft.net/tutorial) is run by a script in CI against
three Rocky Linux containers, and that script fails unless the app answers
through every node's proxy, from both of its instances.
