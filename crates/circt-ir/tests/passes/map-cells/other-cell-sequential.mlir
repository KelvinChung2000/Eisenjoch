// RUN: opt --technology=tests/technologies/small-multiplier --passes=map-cells,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @one_cell(
// CHECK: hw.instance "product_0" @"$mul_12x9"<A_SIGNED: i1 = false, B_SIGNED: i1 = true, OUTPUT_REGS: i1 = true>(CLK: {{%.+}}: i1, A: %a: i12, B: %b: i9, EN_OUT: %e: i1) -> (Y: i21)
// CHECK: seq.firreg %product_0.Y clock %clk : i21
hw.module @one_cell(in %clk : !seq.clock, in %a : i12, in %b : i9, in %e : i1, out y : i21) {
  %c0 = hw.constant 0 : i9
  %0 = comb.concat %c0, %a : i9, i12
  %1 = comb.extract %b from 8 : (i9) -> i1
  %2 = comb.replicate %1 : (i1) -> i12
  %3 = comb.concat %2, %b : i12, i9
  %a1 = seq.firreg %0 clock %clk : i21
  %p = comb.mul %0, %3 : i21
  %p1 = seq.firreg %4 clock %clk : i21
  %4 = comb.mux %e, %p, %p1 : i21
  %p2 = seq.firreg %p1 clock %clk : i21
  hw.output %p2 : i21
}

// CHECK-LABEL: hw.module @split(
// CHECK: comb.extract %a from 0 : (i16) -> i12
// CHECK: hw.instance "product_0.0" @"$mul_12x9"<A_SIGNED: i1 = false, B_SIGNED: i1 = false, OUTPUT_REGS: i1 = false>
// CHECK: comb.extract %a from 12 : (i16) -> i4
// CHECK: hw.instance "product_0.1" @"$mul_12x9"<A_SIGNED: i1 = false, B_SIGNED: i1 = false, OUTPUT_REGS: i1 = false>
// CHECK: comb.add {{(bin )?}}{{%.+}}, {{%.+}}, %c : i24
hw.module @split(in %a : i16, in %b : i8, in %c : i24, out y : i24) {
  %c0_i8 = hw.constant 0 : i8
  %c0_i16 = hw.constant 0 : i16
  %0 = comb.concat %c0_i8, %a : i8, i16
  %1 = comb.concat %c0_i16, %b : i16, i8
  %p = comb.mul %0, %1 : i24
  %s = comb.add %p, %c : i24
  hw.output %s : i24
}

// CHECK-LABEL: hw.module @reset(
// CHECK: hw.instance "product_0" @"$mul_12x9"<A_SIGNED: i1 = false, B_SIGNED: i1 = false, OUTPUT_REGS: i1 = false>
// CHECK: seq.firreg {{%.+}} clock %clk reset sync %r, %c0_i9 : i9
hw.module @reset(in %clk : !seq.clock, in %a : i9, in %b : i9, in %r : i1, out y : i9) {
  %c0 = hw.constant 0 : i9
  %p = comb.mul %a, %b : i9
  %p1 = seq.firreg %p clock %clk reset sync %r, %c0 : i9
  hw.output %p1 : i9
}
