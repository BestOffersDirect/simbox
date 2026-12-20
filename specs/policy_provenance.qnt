// One candidate per decision. Any ordered search can return only an admitted
// candidate. Membership of the requested step is the only relevant bit of
// each policy list, so these two booleans cover every list, including empty.
module policy_provenance {
  pure val mandatory = Set("sign", "archive", "release", "kmp-link", "xcode-asset")
  pure val steps = mandatory.union(Set("preflight", "build", "test", "xctest",
    "verify", "boot", "dev-run", "sweep"))
  pure val provenances = Set("apple-hardware", "physical-device", "linux-emulated",
    "linux-kvm", "android-host", "external-provider")
  type Query = { kind: str, source: str, extra: bool, denied: bool, eligible: bool }
  // eligible combines readiness, step support and backend/attestation agreement.
  var query: Query
  var admitted: bool

  pure def route(q: Query): bool =
    q.eligible and not(q.denied) and
      (not(mandatory.contains(q.kind) or q.extra) or
        Set("apple-hardware", "physical-device").contains(q.source))

  action decide(q: Query): bool = all { query' = q, admitted' = route(q) }
  action init = decide({ kind: "boot", source: "linux-emulated",
    extra: false, denied: false, eligible: true })
  action step = {
    nondet k = steps.oneOf()
    nondet p = provenances.oneOf()
    nondet x = Bool.oneOf()
    nondet d = Bool.oneOf()
    nondet e = Bool.oneOf()
    decide({ kind: k, source: p, extra: x, denied: d, eligible: e })
  }

  val inv = all {
    admitted implies (query.eligible and not(query.denied)),
    (admitted and (query.extra or mandatory.contains(query.kind))) implies
      (query.source == "apple-hardware" or query.source == "physical-device"),
    (query.eligible and not(query.denied) and
      (query.source == "apple-hardware" or query.source == "physical-device" or
        (not(query.extra) and not(mandatory.contains(query.kind))))) implies admitted,
  }

  run emptyOverrideTest = init
    .then(decide({ kind: "sign", source: "linux-kvm", extra: false, denied: false, eligible: true }))
    .expect(not(admitted))
    .then(decide({ kind: "sign", source: "apple-hardware", extra: false, denied: false, eligible: true }))
    .expect(admitted)
}
