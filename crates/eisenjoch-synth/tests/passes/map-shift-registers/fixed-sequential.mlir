// RUN: opt --technology=../../technologies/xc7 --passes=map-shift-registers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @row(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK-NOT: seq.firreg
// CHECK: hw.output %r3.Q : i1
hw.module @row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  hw.output %r3 : i1
}

// CHECK-LABEL: hw.module @short_row(
// CHECK-NOT: hw.instance
// CHECK-COUNT-2: seq.firreg
hw.module @short_row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  hw.output %r2 : i1
}

// CHECK-LABEL: hw.module @word(
// CHECK: hw.instance "r[3]" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c3_i4: i4) -> (Q: i1)
// CHECK-NOT: seq.firreg
hw.module @word(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r = seq.firreg %0 clock %clk : i4
  %0 = comb.concat %1, %d : i3, i1
  %1 = comb.extract %r from 0 : (i4) -> i3
  %2 = comb.extract %r from 3 : (i4) -> i1
  hw.output %2 : i1
}

// CHECK-LABEL: hw.module @falling_edge_and_enable(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = true, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %e: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK-NOT: seq.firreg
hw.module @falling_edge_and_enable(in %clk : !seq.clock, in %d : i1, in %e : i1, out q : i1) {
  %falling = seq.clock_inv %clk
  %r1 = seq.firreg %0 clock %falling : i1
  %0 = comb.mux %e, %d, %r1 : i1
  %r2 = seq.firreg %1 clock %falling : i1
  %1 = comb.mux %e, %r1, %r2 : i1
  %r3 = seq.firreg %2 clock %falling : i1
  %2 = comb.mux %e, %r2, %r3 : i1
  hw.output %r3 : i1
}

// CHECK-LABEL: hw.module @starts(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = -3>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
hw.module @starts(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk preset 1 : i1
  %r2 = seq.firreg %r1 clock %clk preset 0 : i1
  %r3 = seq.firreg %r2 clock %clk preset 1 : i1
  hw.output %r3 : i1
}

// CHECK-LABEL: hw.module @other_reader(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK: %r4 = seq.firreg %r3.Q clock %clk : i1
// CHECK: %r5 = seq.firreg %r4 clock %clk : i1
// CHECK: comb.and %r3.Q, %s : i1
hw.module @other_reader(in %clk : !seq.clock, in %d : i1, in %s : i1, out q : i1, out inner : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %r5 = seq.firreg %r4 clock %clk : i1
  %0 = comb.and %r3, %s : i1
  hw.output %r5, %0 : i1, i1
}

// CHECK-LABEL: hw.module @other_enable(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK: %r4 = seq.firreg
// CHECK: comb.mux %e, %r3.Q, %r4 : i1
hw.module @other_enable(in %clk : !seq.clock, in %d : i1, in %e : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %0 clock %clk : i1
  %0 = comb.mux %e, %r3, %r4 : i1
  hw.output %r4 : i1
}

// CHECK-LABEL: hw.module @reset(
// CHECK-NOT: hw.instance
// CHECK-COUNT-6: seq.firreg
hw.module @reset(in %clk : !seq.clock, in %d : i1, in %r : i1, out q : i1, out p : i1) {
  %false = hw.constant false
  %r1 = seq.firreg %d clock %clk reset sync %r, %false : i1
  %r2 = seq.firreg %r1 clock %clk reset sync %r, %false : i1
  %r3 = seq.firreg %r2 clock %clk reset sync %r, %false : i1
  %a1 = seq.firreg %d clock %clk reset async %r, %false : i1
  %a2 = seq.firreg %a1 clock %clk reset async %r, %false : i1
  %a3 = seq.firreg %a2 clock %clk reset async %r, %false : i1
  hw.output %r3, %a3 : i1, i1
}

// CHECK-LABEL: hw.module @equal_rows(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK-NOT: hw.instance
// CHECK: comb.replicate %r3.Q : (i1) -> i2
hw.module @equal_rows(in %clk : !seq.clock, in %d : i1, out q : i2) {
  %0 = comb.replicate %d : (i1) -> i2
  %r1 = seq.firreg %0 clock %clk : i2
  %r2 = seq.firreg %r1 clock %clk : i2
  %r3 = seq.firreg %r2 clock %clk : i2
  hw.output %r3 : i2
}

// CHECK-LABEL: hw.module @constant_row(
// CHECK-NOT: hw.instance
// CHECK: hw.output %true : i1
hw.module @constant_row(in %clk : !seq.clock, out q : i1) {
  %true = hw.constant true
  %r1 = seq.firreg %true clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  hw.output %r3 : i1
}

// CHECK-LABEL: hw.module @long_row(
// CHECK: {{%.+}}, [[LAST:%.+]] = hw.instance "r[31]" @"$shift_register"<{{.*}}DEPTH: i32 = 32{{.*}}>({{.*}}D: %d: i1, {{.*}}) -> (Q: i1, LAST: i1)
// CHECK: hw.instance "r[39]" @"$shift_register_16"<{{.*}}>({{.*}}D: [[LAST]]: i1, TAP: %c7_i4: i4) -> (Q: i1)
// CHECK-NOT: seq.firreg
hw.module @long_row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r = seq.firreg %0 clock %clk : i40
  %0 = comb.concat %1, %d : i39, i1
  %1 = comb.extract %r from 0 : (i40) -> i39
  %2 = comb.extract %r from 39 : (i40) -> i1
  hw.output %2 : i1
}
