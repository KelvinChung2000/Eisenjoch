// RUN: opt --technology=tests/technologies/fixed-shift-register --passes=map-shift-registers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @row(
// CHECK: hw.instance "r4" @"$delay"<DEPTH: i32 = 4>(CLK: {{%.+}}: i1, D: %d: i1) -> (Q: i1)
// CHECK-NOT: seq.firreg
hw.module @row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk preset 0 : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  hw.output %r4 : i1
}

// CHECK-LABEL: hw.module @short_row(
// CHECK-NOT: hw.instance
// CHECK-COUNT-3: seq.firreg
hw.module @short_row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  hw.output %r3 : i1
}

// CHECK-LABEL: hw.module @enable(
// CHECK-NOT: hw.instance
// CHECK-COUNT-4: seq.firreg
hw.module @enable(in %clk : !seq.clock, in %d : i1, in %e : i1, out q : i1) {
  %r1 = seq.firreg %0 clock %clk : i1
  %0 = comb.mux %e, %d, %r1 : i1
  %r2 = seq.firreg %1 clock %clk : i1
  %1 = comb.mux %e, %r1, %r2 : i1
  %r3 = seq.firreg %2 clock %clk : i1
  %2 = comb.mux %e, %r2, %r3 : i1
  %r4 = seq.firreg %3 clock %clk : i1
  %3 = comb.mux %e, %r3, %r4 : i1
  hw.output %r4 : i1
}

// CHECK-LABEL: hw.module @starts_high(
// CHECK-NOT: hw.instance
// CHECK-COUNT-4: seq.firreg
hw.module @starts_high(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk preset 1 : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  hw.output %r4 : i1
}

// CHECK-LABEL: hw.module @tap(
// CHECK: hw.instance "r4" @"$delay"<DEPTH: i32 = 4>
// CHECK: %r5 = seq.firreg %r4.Q clock %clk : i1
// CHECK: comb.mux %a, %r5, %r4.Q : i1
hw.module @tap(in %clk : !seq.clock, in %d : i1, in %a : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %r5 = seq.firreg %r4 clock %clk : i1
  %0 = comb.mux %a, %r5, %r4 : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @long_row(
// CHECK: hw.instance "r[7]" @"$delay{{(.1)?}}"<DEPTH: i32 = 8>(CLK: {{%.+}}: i1, D: %d: i1) -> (Q: i1)
// CHECK: hw.instance "r[11]" @"$delay{{(.1)?}}"<DEPTH: i32 = 4>(CLK: {{%.+}}: i1, D: %r5B75D.Q: i1) -> (Q: i1)
// CHECK: seq.firreg
hw.module @long_row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r = seq.firreg %0 clock %clk : i13
  %0 = comb.concat %1, %d : i12, i1
  %1 = comb.extract %r from 0 : (i13) -> i12
  %2 = comb.extract %r from 12 : (i13) -> i1
  hw.output %2 : i1
}
