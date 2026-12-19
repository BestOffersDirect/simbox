// Logical operation IDs survive lost replies and reconnects. A retry with a
// different payload is a conflict. Only a durable lookup resolves uncertainty.
module fault_proxy {
  pure val ids = Set(0, 1)
  type Row = { payload: int, commits: int, status: str }
  type Proxy = { online: bool, rows: int -> Row }
  pure val empty = { payload: -1, commits: 0, status: "new" }
  pure val initial = { online: true, rows: ids.mapBy(i => empty) }
  var seed: int
  var tick: int
  var proxy: Proxy
  var before: Proxy
  var fault: str
  var request: (int, int)

  // Pure schedule independent of retry choices, wall time and operation ID.
  pure def inject(base: int, at: int): str = {
    val index = (base + at) % 6
    if (index == 0) "drop_after_commit"
    else if (index == 1) "offline"
    else if (index == 3) "reconnect"
    else "deliver"
  }

  action start(base: int): bool = all {
    seed' = base, tick' = 0, proxy' = initial, before' = initial,
    fault' = "none", request' = (0, 0),
  }
  action init = {
    nondet base = 0.to(5).oneOf()
    start(base)
  }

  pure def deliver(s: Proxy, id: int, payload: int, mode: str): Proxy = {
    val row = s.rows.get(id)
    if (mode == "offline") { ...s, online: false }
    else if (mode == "reconnect") { ...s, online: true }
    else if (not(s.online) or (row.payload != -1 and row.payload != payload)) s
    // Reconciliation reads the journal. It never re-executes the mutation.
    else if (row.status == "uncertain" and row.commits == 1)
      { ...s, rows: s.rows.set(id, { ...row, status: "confirmed" }) }
    else if (row.status != "new") s
    else {
      val outcome = if (mode == "drop_after_commit") "uncertain" else "confirmed"
      val committed = { payload: payload, commits: row.commits + 1, status: outcome }
      { ...s, rows: s.rows.set(id, committed) }
    }
  }

  action send(id: int, payload: int): bool = {
    val mode = inject(seed, tick)
    all {
      seed' = seed, tick' = tick + 1, fault' = mode, request' = (id, payload),
      before' = proxy, proxy' = deliver(proxy, id, payload, mode),
    }
  }
  action step = {
    nondet id = ids.oneOf()
    nondet payload = Set(0, 1).oneOf()
    send(id, payload)
  }

  val inv = all {
    (tick > 0) implies fault == inject(seed, tick - 1),
    (fault == "offline") implies not(proxy.online),
    (fault == "reconnect") implies proxy.online,
    (not(before.online) or Set("offline", "reconnect").contains(fault)) implies proxy.rows == before.rows,
    ids.forall(i => {
      val old = before.rows.get(i)
      val row = proxy.rows.get(i)
      all {
        row.commits >= old.commits and row.commits <= 1,
        (row.status == "new") == (row.commits == 0),
        (old.commits == 1) implies row.payload == old.payload,
        (request._1 != i or (old.payload >= 0 and old.payload != request._2)) implies row == old,
        (row.commits > old.commits) implies
          (row.payload == request._2 and ((row.status == "uncertain") == (fault == "drop_after_commit"))),
        (old.status == "uncertain" and row.status != old.status) implies
          (row.status == "confirmed" and old.commits == 1 and before.online and request == (i, old.payload)),
        (old.status == "confirmed") implies row == old,
      }
    }),
  }

  run lostReplyTest = start(0)
    .then(send(0, 1)).expect(proxy.rows.get(0).status == "uncertain" and inv)
    .then(send(0, 1)).then(send(0, 1)).expect(not(proxy.online) and inv)
    .then(send(0, 1)).expect(proxy.online and proxy.rows.get(0).status == "uncertain")
    .then(send(0, 0)).expect(proxy.rows.get(0).status == "uncertain" and inv)
    .then(send(0, 1)).expect(proxy.rows.get(0).status == "confirmed" and inv)
    .then(send(0, 1)).expect(proxy.rows.get(0).commits == 1 and inv)

  run independentOperationsTest = start(4)
    .then(send(0, 0)).then(send(1, 0))
    .expect(ids.forall(i => proxy.rows.get(i).status == "confirmed") and inv)
}
