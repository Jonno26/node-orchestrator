# Node dashboard

The dashboard polls the radio nodes through the USB gateway, keeps a week of readings and
shows them in a web page. It is one program: `examples/telemetry_dashboard.rs`, with the
work done in `src/monitor/`.

- [Run it](#run-it)
- [What the page shows](#what-the-page-shows)
- [Add a sensor](#add-a-sensor)
- [Add a node](#add-a-node)
- [Move it to a Raspberry Pi](#move-it-to-a-raspberry-pi)
- [How the web page works](#how-the-web-page-works)
- [How the database works](#how-the-database-works)

## Run it

Flash `gateway_node` on the gateway board and `rx_node` on the nodes, plug in the gateway,
then:

```text
cargo run --release --example telemetry_dashboard
```

Open <http://127.0.0.1:8080>. Press Ctrl+C in the terminal to stop.

To try it without hardware, add `-- --simulate`. It uses its own database, so pretend
readings never mix with real ones.

| Option | Default | Meaning |
|---|---|---|
| `--port PORT` | found by USB ids | Gateway serial port, such as `COM4` or `/dev/ttyACM0` |
| `--bind ADDRESS` | `127.0.0.1:8080` | Address to serve the page on |
| `--db FILE` | `data/telemetry.db` | Database file |
| `--poll-secs N` | 30 | Seconds between readings |
| `--discover-hours N` | 6 | Hours between searches for new nodes |
| `--simulate` | off | Use a pretend gateway with two nodes |

By default only the computer running the dashboard can open the page. To open it from a
phone or another computer, use `--bind 0.0.0.0:8080` and go to `http://<its IP
address>:8080`. **There is no login**, so anyone on that network can see the page, edit
labels and ping nodes. Only do this on a network you trust, and don't forward the port to
the internet.

Only one program can use the gateway's serial port at a time. Stop the dashboard before
running `usb_telemetry`.

## What the page shows

| Status | Meaning |
|---|---|
| Green, Online | The node answers commands |
| Red, Offline | The node missed two requests in a row, 2 seconds apart |
| Red, Not found yet | The node has never answered |
| Grey, Unknown | Nodes can't be checked because the gateway isn't connected |

"Found 1/2" counts nodes that have ever answered, out of those in `AVAILABLE_NODES`.

- Nodes that have been found are checked at every poll, so they recover quickly.
- Nodes that have never been found are looked for at startup, every 6 hours, and when you
  press **Scan now**.
- "Online for" is how long the dashboard has seen the node online. Restarting the dashboard
  starts it again. A node that reboots between two polls isn't noticed.
- Time when the dashboard wasn't running, or had no gateway, is "Not checked". It isn't
  counted in the online percentage.
- "Sensor fault" means the node answers but its sensor doesn't work. `rx_node` sends -1 for
  both temperature and humidity when a sensor read fails. These values aren't stored.

## Add a sensor

Each sensor is a command that a node answers with some numbers. Once the host knows the
command and how to decode the answer, everything else follows: storage, the API, tiles,
charts and statistics.

**Give each sensor its own command.** Don't make the `GetTelemetry` reply longer: the host
accepts exactly 8 bytes, so nodes with old and new firmware couldn't be used together.

This example adds air pressure, sent as one big-endian `f32` in hPa.

### 1. Firmware (`stm32f4-rs`)

In `src/command/mod.rs`, add the command to the `Command` enum with the next free number,
and to `convert_from`:

```rust
GetPressure = 5,
```

```rust
5 => Command::GetPressure,
```

In `examples/rx_node.rs`, read the sensor in the main loop, next to the temperature, and
keep the value in a variable. Pass it to `build_response`, which must not read sensors
itself because the gateway is waiting for the reply. Then answer the command there:

```rust
Command::GetPressure => match pressure {
    Some(hpa) => write_data(data, &f32::to_be_bytes(hpa)),
    // This node has no pressure sensor.
    None => (NodeStatus::Unsupported, 0),
},
```

**Flash the gateway as well as the nodes.** The gateway rejects commands it doesn't know,
with "unknown command", before they reach a node.

### 2. Host command (`src/protocol.rs`)

Add the same number to the host's `Command` enum:

```rust
/// Air pressure in hPa, as a big-endian `f32`.
GetPressure = 5,
```

### 3. Decoder and list entry (`src/monitor/sensors.rs`)

Add an entry to `SENSORS`:

```rust
Sensor {
    name: "Pressure",
    command: Command::GetPressure,
    metrics: &[Metric { key: "pressure_hpa", name: "Pressure", unit: "hPa", decimals: 0 }],
    decode: decode_pressure,
},
```

And the decoder:

```rust
/// Decodes [`Command::GetPressure`].
fn decode_pressure(payload: &[u8]) -> Decoded {
    let Ok(bytes) = <[u8; 4]>::try_from(payload) else {
        return Decoded::Malformed;
    };
    let hpa = f32::from_be_bytes(bytes);
    if !hpa.is_finite() {
        return Decoded::Fault;
    }
    Decoded::Reading(vec![hpa.into()])
}
```

- `key` is stored with every reading. Changing it later hides the history under the old
  name.
- A sensor can have several metrics. Return the values in the same order as `metrics`.
- Return `Fault` for whatever the firmware sends when a read fails. Don't let it through as
  a reading, or it will spoil the charts and averages.

### 4. Simulator (`src/monitor/simulate.rs`)

The compiler will ask for the new command here. Return a plausible value:

```rust
Command::GetPressure => Ok(1013.0f32.to_be_bytes().to_vec()),
```

### 5. Test it

Add to `src/monitor/sensors/tests.rs`:

```rust
#[test]
fn pressure_is_one_float() {
    assert_eq!(decode_pressure(&1013.0f32.to_be_bytes()), Decoded::Reading(vec![1013.0]));
    assert_eq!(decode_pressure(&[0; 8]), Decoded::Malformed);
}
```

```text
cargo test
cargo run --example telemetry_dashboard -- --simulate
```

Pressure now has a reading on each tile, and a chart with minimum, average and maximum when
you open a node.

A node that answers "not supported" isn't asked for that sensor again until it next comes
online, so nodes with different sensors can be mixed. After reflashing a node with a new
sensor, restart the dashboard to be sure it asks again.

### Sensors that need more than this

- **GPS:** latitude and longitude can be two metrics, but they would be shown as two
  charts. A map needs a new view in `web/app.js`.
- **IMU:** a poll every 30 seconds misses short movements. Have the node remember "moved
  since the last poll" and send that as 0 or 1.

## Add a node

1. In `stm32f4-rs/src/lib.rs`, add the id to `RX_NODES`, and flash the gateway. Ids 1 and 2
   are already there.
2. In `node-orchestrator/src/lib.rs`, add the same id to `AVAILABLE_NODES`.
3. Flash the node with its own id. `rx_node.rs` uses `RX1_NODE_ID` in several places; use
   `RX2_NODE_ID` in all of them for node 2.
4. Switch the node on and press **Scan now**.

## Move it to a Raspberry Pi

These steps haven't been tried on a Pi yet.

1. Install Rust from <https://rustup.rs>, and the build tools:
   `sudo apt install build-essential pkg-config libudev-dev`
2. Allow your user to open serial ports, then log out and in again:
   `sudo usermod -aG dialout $USER`
3. Copy this repository to the Pi. To keep labels and history, stop the dashboard on the PC
   and copy `data/telemetry.db` too.
4. Run it so that other devices can open the page:
   `cargo run --release --example telemetry_dashboard -- --bind 0.0.0.0:8080`

Check that the Pi's clock is right (`timedatectl`), because readings are stored with its
time. Starting the dashboard when the Pi boots isn't set up yet.

## How the web page works

You don't need front-end experience for this section. A web page is made of three kinds of
file, and this one has one of each, all in `web/`:

| File | Language | Job | Compare it to |
|---|---|---|---|
| `index.html` | HTML | What is on the page: headings, buttons, empty boxes to fill | The frame of a house |
| `style.css` | CSS | How it looks: colours, sizes, layout, dark mode, phone layout | Paint and furniture |
| `app.js` | JavaScript | What it does: fetches data, fills the boxes, reacts to clicks | Wiring and switches |

There is no framework and no build step. The browser runs these files as they are written.

### The parts

```text
 +-------------------- the dashboard program (Rust) ---------------------+
 |                                                                       |
 |  +---------------+   saves    +------------+   reads   +------------+ |
 |  | Poller        |----------->| Database   |---------->| Web server | |
 |  | poller.rs     |            | store.rs   |<----------| web.rs     | |
 |  |               |            +------------+   labels  |            | |
 |  |               |--- latest status and readings ----->|            | |
 |  |               |<-- "Ping now", "Scan now" ----------|            | |
 |  +---------------+                                     +------------+ |
 |         ^                                                    ^        |
 +---------|----------------------------------------------------|--------+
           | USB                                                | HTTP
           v                                                    v
     Gateway ))) radio ((( Nodes                    Browser running app.js
```

The browser never talks to the gateway or the database. It only asks the web server, and
the web server asks the other parts. The poller works whether or not a page is open, so
readings are saved even when nobody is looking.

### Opening the page

```text
 Browser                                    Web server
    |                                           |
    |-- GET / --------------------------------->|
    |<------------------------- index.html -----|   the page, with empty boxes
    |-- GET /style.css, GET /app.js ----------->|
    |<--------------- how it looks, what it does|
    |                                           |
    |   app.js starts running                   |
    |-- GET /api/state ------------------------>|
    |<------- status and readings of all nodes -|
    |                                           |
    |   app.js creates one tile per node        |
    |                                           |
    |-- GET /api/state ------------------------>|   again every 5 seconds
    |<------------------------------------------|
```

The page keeps itself up to date by asking again every 5 seconds. The server never sends
anything without being asked. Charts are fetched again every 30 seconds.

Asking doesn't make the poller read the nodes. The page shows the latest reading the
poller has, which can be up to 30 seconds old.

### What the server sends

Answers from addresses that start with `/api/` are JSON: plain text made of names and
values. This is a shortened answer from `/api/state`:

```json
{
  "found": 1,
  "expected": 2,
  "online": 1,
  "gateway": { "connected": true, "name": "COM4" },
  "nodes": [
    {
      "id": 1,
      "label": "Living room",
      "status": "online",
      "readings": { "temp_c": { "ts": 1798074627000, "value": 21.4 } }
    }
  ]
}
```

With the dashboard running, open <http://127.0.0.1:8080/api/state> in a browser to see the
real thing.

| Address | Used for |
|---|---|
| `GET /api/state` | Everything on the tiles and in the page header |
| `GET /api/nodes/1/history?range=24h` | Charts, min / average / max and the contact strip. The range is `1h`, `24h` or `7d` |
| `GET /api/nodes/1/commands` | The command log, newest 100 |
| `PUT /api/nodes/1/label` | Saving a label |
| `POST /api/nodes/1/ping` | **Ping now** |
| `POST /api/scan` | **Scan now** |

`GET` reads something. `PUT` and `POST` change something or make something happen.

### From data to a tile

```text
   /api/state                     app.js                          the page
 +---------------------+    +--------------------+    +---------------------------+
 | "status": "online"  |--->| showStatus()       |--->| ● Online           Node 1 |
 | "label": "Living.." |--->| nameEditor()       |--->| Living room    Edit label |
 | "temp_c": 21.4      |--->| updateTile()       |--->| 21.4 °C         48 % RH   |
 | "since": 17980...   |--->| sinceText()        |--->| Online for 3h 12m         |
 +---------------------+    +--------------------+    +---------------------------+
```

`app.js` creates each tile once, then only changes the text in it. That is why a label you
are typing isn't lost when the page refreshes.

### What happens on a click

Opening a tile doesn't load a new page. The address changes to `#/node/1`, and `app.js`
hides the tiles and shows the details of node 1:

```text
 click a tile --> address becomes #/node/1 --> route() in app.js
                                                  |
                       +--------------------------+--------------------------+
                       v                          v                          v
                 hide the tiles           fetch the history          fetch the command
                 show the details         drawHistory()              log, refreshLog()
                                                  |
                                                  v
                                          drawChart() turns each reading
                                          into a point on a line
```

**Ping now** goes all the way to the node and back:

```text
 Browser          Web server          Poller          Gateway          Node
    |-- POST ping --->|                  |                |              |
    |                 |-- please ping -->|                |              |
    |                 |                  |-- USB -------->|-- radio ---->|
    |                 |                  |<-------- ACK --|<-------------|
    |                 |                  |  saves it in the command log
    |                 |<---- result -----|                |              |
    |<-- "ACK, 38 ms" |                  |                |              |
```

The web server hands the request to the poller because only one part of the program can use
the USB port.

### Changing the page

| To change | Edit |
|---|---|
| Colours | The list at the top of `style.css`. The second list is for dark mode |
| Wording or the order of sections | `index.html`, or the text in `app.js` for anything that changes |
| What a tile shows | `createTile()` and `updateTile()` in `app.js` |
| What the details show | `updateDetail()` in `app.js` |
| How charts are drawn | `drawChart()` in `app.js` |
| How often the page refreshes | `STATE_MS` and `HISTORY_MS` at the top of `app.js` |

The three files are built into the program, so **stop the dashboard and run it again after
a change**, then reload the page. Use `--simulate` while you work on it. If something
doesn't work, press F12 in the browser: the Console tab shows errors from `app.js`, and the
Network tab shows each request and its answer.

## How the database works

### Where the data is

Yes, everything is in one local file: `data/telemetry.db`. Nothing is sent to the internet.

The dashboard creates it in the folder you run the command from, which is normally this
repository. **It isn't part of the repository's history**: `.gitignore` lists `/data`, so
Git never commits or uploads it. Two consequences:

- A fresh clone starts with no history or labels.
- `git clean -x` deletes ignored files, including this one.

Use `--db` to keep the file somewhere else, such as `--db D:/telemetry/nodes.db`.

The file is a SQLite database. SQLite is a library built into the dashboard, not a separate
program or an online service, so there is nothing to install, sign up for or pay for.

While the dashboard runs, two more files sit next to it: `telemetry.db-wal` holds the newest
changes before they are moved into the main file, and `telemetry.db-shm` helps to read them.
Don't delete them while it runs. They disappear when you stop it with Ctrl+C.

### What is in it

```text
 nodes                       one row per node, never deleted
 +----+-------------+------------+-----------+
 | id | label       | first_seen | last_seen |
 +----+-------------+------------+-----------+
 |  1 | Living room | ...        | ...       |
 +----+-------------+------------+-----------+
    |
    |  node_id in each table below says which node a row is about
    |
    +--> samples          one row per number:   node 1, temp_c, time, 21.4
    |
    +--> status_events    one row per change:   node 1, time, offline
    |
    +--> command_log      one row per command:  node 1, time, Ping, NACK,
                                                node did not answer, 412 ms
```

Every 30 seconds, each online node adds two rows to `samples` (temperature and humidity) and
one to `command_log`. `status_events` only grows when a node's status changes. Times are
milliseconds since 1970, in UTC.

### How much space it takes

**About 5 MB for a week with two nodes**, plus about 4 MB for the `-wal` file while the
dashboard runs. That is roughly the size of one or two phone photos.

| Kept for 7 days | Rows |
|---|---|
| `samples`: 2 nodes × 2 values × 2,880 polls a day × 7 | 80,640 |
| `command_log`: 2 nodes × 2,880 polls a day × 7 | 40,320 |

These sizes come from filling a database with the same tables. Doubling the values and
commands, as two more sensors might, took about 10 MB. Polling more often grows it in
proportion: `--poll-secs 10` would take about 15 MB.

### Why it doesn't fill the disk

You don't have to clear anything. The dashboard deletes rows older than 7 days when it
starts and every hour while it runs:

```text
            7 days ago                                     now
 ---------------|-------------------------------------------|---> time
  deleted every |                   kept                    |
  hour          |                                           |
```

It removes old rows one hour at a time. It doesn't wipe the file each week, so you always
have the last 7 days. The space from deleted rows is used again for new ones, so the file
grows for the first week and then stays the same size:

| Running for | Database file |
|---|---|
| Half a week | 2.0 MB |
| 1 week | 4.6 MB |
| 2 weeks | 4.9 MB |
| 4 weeks | 5.0 MB |

Two things are kept for longer, and both stay tiny: the `nodes` table, so labels survive,
and each node's last status from before the 7 days, so the contact strip knows how it began.

If the dashboard isn't running, nothing is deleted, but nothing is added either.

### Common jobs

| To | Do this |
|---|---|
| Keep more or less history | Change `KEEP_MS` in `src/monitor/poller.rs`. The page only shows up to 7 days |
| Back it up | Stop the dashboard with Ctrl+C, then copy `telemetry.db` |
| Start again from nothing | Stop the dashboard, then delete the `data` folder. This also deletes the labels, and any `--simulate` data |
| Look inside | Open the file in [DB Browser for SQLite](https://sqlitebrowser.org), a free program |

The file doesn't shrink if you shorten the history: the free space stays in it for new rows.
To shrink it, stop the dashboard and use "Compact Database" in DB Browser.
