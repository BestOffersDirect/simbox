// Finite checkpoint tree with an injective content address for (parent, bit).
// Key 0 is the immutable root. Overlays never alias the committed objects.
module world_fork {
  type Blob = { key: int, parent: int, bit: int }
  type Fork = { base: int, bit: int }
  type Store = { objects: Set[Blob], forks: int -> Fork, staged: Set[int] }
  pure val writers = Set(0, 1)
  pure val root = { key: 0, parent: 0, bit: 0 }
  pure val closed = { base: -1, bit: 0 }
  pure val initial = { objects: Set(root), forks: writers.mapBy(i => closed), staged: Set() }
  pure def address(parent: int, bit: int): int = 2 * parent + bit + 1
  pure def addresses(s: Store): Set[int] = s.objects.map(o => o.key)
  pure def referenced(s: Store, k: int): bool =
    writers.exists(i => s.forks.get(i).base == k) or s.objects.exists(o => o.parent == k)

  var store: Store
  var before: Store
  var operation: str
  var writer: int
  var requested: int

  action init = all {
    store' = initial, before' = initial,
    operation' = "init", writer' = 0, requested' = 0,
  }

  pure def applyOp(s: Store, op: str, i: int, k: int): Store = {
    val f = s.forks.get(i)
    val digest = address(f.base, f.bit)
    val candidate = { key: digest, parent: f.base, bit: f.bit }
    val writable = f.base >= 0 and not(s.staged.contains(i))
    if (op == "fork" and f == closed and addresses(s).contains(k))
      { ...s, forks: s.forks.set(i, { base: k, bit: 0 }) }
    else if (op == "write" and writable)
      { ...s, forks: s.forks.set(i, { ...f, bit: 1 - f.bit }) }
    else if (op == "close" and writable)
      { ...s, forks: s.forks.set(i, closed) }
    else if (op == "stage" and writable and digest <= 14)
      { ...s, staged: s.staged.union(Set(i)) }
    // Staging pins the overlay until abort or atomic publication. An existing
    // key can only be reused after verifying the complete contents.
    else if (op == "publish" and s.staged.contains(i) and k == digest and
        (not(addresses(s).contains(k)) or s.objects.contains(candidate)))
      { objects: s.objects.union(Set(candidate)), staged: s.staged.exclude(Set(i)),
        forks: s.forks.set(i, { base: k, bit: 0 }) }
    else if (op == "crash") { ...s, staged: Set() }
    else if (op == "gc" and k != 0 and not(referenced(s, k)))
      { ...s, objects: s.objects.filter(o => o.key != k) }
    else s
  }

  action perform(op: str, i: int, k: int): bool = all {
    before' = store, store' = applyOp(store, op, i, k),
    operation' = op, writer' = i, requested' = k,
  }

  action step = {
    nondet i = writers.oneOf()
    nondet k = addresses(store).oneOf()
    nondet op = Set("fork", "write", "close", "stage", "publish", "crash", "gc").oneOf()
    val f = store.forks.get(i)
    any {
      perform(op, i, k),
      perform("publish", i, address(f.base, f.bit)),
      perform("stage", i, k),
    }
  }

  // Every retained non-root points strictly backwards to a retained object.
  // Induction on the key therefore protects the entire active lineage.
  val lineage = all {
    store.objects.contains(root),
    store.objects.size() == addresses(store).size(),
    store.objects.forall(o => o == root or
      (o.key == address(o.parent, o.bit) and o.parent < o.key and addresses(store).contains(o.parent))),
    writers.forall(i => store.forks.get(i) == closed or addresses(store).contains(store.forks.get(i).base)),
    store.staged.forall(i => writers.contains(i) and store.forks.get(i) != closed),
  }

  val inv = all {
    lineage,
    writers.forall(i => i == writer or store.forks.get(i) == before.forks.get(i)),
    (operation == "write") implies store.forks.get(writer).base == before.forks.get(writer).base,
    (operation == "crash") implies
      (store.objects == before.objects and store.forks == before.forks and store.staged == Set()),
    before.objects.forall(o => store.objects.contains(o) or
      (operation == "gc" and requested == o.key and not(referenced(before, o.key)))),
    store.objects.forall(o => before.objects.contains(o) or
      (operation == "publish" and before.staged.contains(writer) and requested == o.key and
        o.parent == before.forks.get(writer).base and o.bit == before.forks.get(writer).bit and
        store.forks.get(writer).base == o.key and not(store.staged.contains(writer)))),
  }

  run simultaneousPublishTest = init
    .then(perform("fork", 0, 0)).then(perform("fork", 1, 0))
    .then(perform("stage", 0, 0)).then(perform("stage", 1, 0))
    .then(perform("publish", 1, 1)).expect(store.staged == Set(0) and inv)
    .then(perform("publish", 0, 1))
    .expect(store.objects == before.objects and store.staged == Set() and
      writers.forall(i => store.forks.get(i).base == 1) and inv)

  run lineageTest = init
    .then(perform("fork", 0, 0)).then(perform("fork", 1, 0))
    .then(perform("write", 0, 0)).then(perform("stage", 0, 0))
    .then(perform("publish", 0, 2))
    .expect(store.forks.get(1).base == 0 and store.forks.get(1).bit == 0)
    .then(perform("stage", 0, 0)).then(perform("publish", 0, 5))
    .then(perform("gc", 1, 2)).then(perform("gc", 1, 5))
    .expect(addresses(store) == Set(0, 2, 5) and inv)
    .then(perform("close", 0, 0)).then(perform("gc", 1, 5))
    .then(perform("gc", 1, 2)).expect(addresses(store) == Set(0) and inv)

  run atomicTest = init
    .then(perform("fork", 0, 0)).then(perform("stage", 0, 0))
    .then(perform("publish", 0, 2)).expect(store.objects == Set(root))
    .then(perform("crash", 0, 0)).expect(store.objects == Set(root) and inv)
    .then(perform("stage", 0, 0)).then(perform("publish", 0, 1))
    .then(perform("crash", 0, 0)).expect(addresses(store) == Set(0, 1) and inv)
    .then(perform("fork", 1, 0)).then(perform("stage", 1, 0))
    .then(perform("publish", 1, 1)).expect(addresses(store) == Set(0, 1) and inv)
}
