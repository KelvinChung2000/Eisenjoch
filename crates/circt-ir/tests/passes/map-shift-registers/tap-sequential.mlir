// RUN: opt --technology=technologies/xc7 --passes=map-shift-registers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @mux_tree(
// CHECK: hw.instance "r4" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 4, CLKPOL: i32 = 1, INIT: i4 = 0>(C: {{%.+}}: i1, D: %d: i1, E: %true: i1, L: %a: i2) -> (Q: i1)
// CHECK-NOT: comb.mux
// CHECK: hw.output %r4.Q : i1
hw.module @mux_tree(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %high = comb.mux %a0, %r4, %r3 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @array(
// CHECK: hw.instance "r4[0]" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 4, CLKPOL: i32 = 1, INIT: i4 = 0>(C: {{%.+}}: i1, D: {{%.+}}: i1, E: %true: i1, L: %a: i2) -> (Q: i1)
// CHECK: hw.instance "r4[1]" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 4, CLKPOL: i32 = 1, INIT: i4 = 0>(C: {{%.+}}: i1, D: {{%.+}}: i1, E: %true: i1, L: %a: i2) -> (Q: i1)
// CHECK-NOT: hw.array_get
hw.module @array(in %clk : !seq.clock, in %d : i2, in %a : i2, out q : i2) {
  %r1 = seq.firreg %d clock %clk : i2
  %r2 = seq.firreg %r1 clock %clk : i2
  %r3 = seq.firreg %r2 clock %clk : i2
  %r4 = seq.firreg %r3 clock %clk : i2
  %0 = hw.array_create %r4, %r3, %r2, %r1 : i2
  %1 = hw.array_get %0[%a] : !hw.array<4xi2>, i2
  hw.output %1 : i2
}

// CHECK-LABEL: hw.module @three_stages(
// CHECK: [[HIGH:%.+]] = comb.extract %a from 1 : (i2) -> i1
// CHECK: [[TAP:%.+]] = comb.concat [[HIGH]], {{%.+}} : i1, i1
// CHECK: hw.instance "r3" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 3, CLKPOL: i32 = 1, INIT: i3 = 0>(C: {{%.+}}: i1, D: %d: i1, E: %true: i1, L: [[TAP]]: i2) -> (Q: i1)
// CHECK-NOT: comb.mux
hw.module @three_stages(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %0 = comb.mux %a1, %r3, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @fixed_row_before(
// CHECK: hw.instance "r3" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 3, CLKPOL: i32 = 1, INIT: i3 = 0>(C: {{%.+}}: i1, D: %d: i1, E: %true: i1, L: {{%.+}}: i2) -> (Q: i1)
// CHECK: hw.instance "r7" @"$__SHIFT_REGISTER{{(.1)?}}"<DEPTH: i32 = 4, CLKPOL: i32 = 1, INIT: i4 = 0>(C: {{%.+}}: i1, D: %r3.Q: i1, E: %true: i1, L: %a: i2) -> (Q: i1)
hw.module @fixed_row_before(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %r5 = seq.firreg %r4 clock %clk : i1
  %r6 = seq.firreg %r5 clock %clk : i1
  %r7 = seq.firreg %r6 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r5, %r4 : i1
  %high = comb.mux %a0, %r7, %r6 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @other_reader(
// CHECK-NOT: hw.instance
// CHECK-COUNT-4: seq.firreg
hw.module @other_reader(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1, out inner : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %high = comb.mux %a0, %r4, %r3 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0, %r2 : i1, i1
}
