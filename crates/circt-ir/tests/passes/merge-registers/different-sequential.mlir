// RUN: opt --passes=merge-registers,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @presets(
// CHECK-NEXT: %a = seq.firreg %d clock %clk preset 0 : i8
// CHECK-NEXT: %b = seq.firreg %d clock %clk preset 1 : i8
// CHECK-NEXT: %c = seq.firreg %d clock %clk : i8
// CHECK-NEXT: hw.output %a, %b, %c
hw.module @presets(in %clk : !seq.clock, in %d : i8, out x : i8, out y : i8, out z : i8) {
  %a = seq.firreg %d clock %clk preset 0 : i8
  %b = seq.firreg %d clock %clk preset 1 : i8
  %c = seq.firreg %d clock %clk : i8
  hw.output %a, %b, %c : i8, i8, i8
}

// CHECK-LABEL: hw.module @clocks(
// CHECK-NEXT: %a = seq.firreg %d clock %clk0 : i8
// CHECK-NEXT: %b = seq.firreg %d clock %clk1 : i8
hw.module @clocks(in %clk0 : !seq.clock, in %clk1 : !seq.clock, in %d : i8, out x : i8, out y : i8) {
  %a = seq.firreg %d clock %clk0 : i8
  %b = seq.firreg %d clock %clk1 : i8
  hw.output %a, %b : i8, i8
}

// CHECK-LABEL: hw.module @resets(
// CHECK: hw.output %a, %b, %c, %e, %f
hw.module @resets(in %clk : !seq.clock, in %r0 : i1, in %r1 : i1, in %d : i8,
                  out v : i8, out w : i8, out x : i8, out y : i8, out z : i8) {
  %c0_i8 = hw.constant 0 : i8
  %c1_i8 = hw.constant 1 : i8
  %a = seq.firreg %d clock %clk : i8
  %b = seq.firreg %d clock %clk reset sync %r0, %c0_i8 : i8
  %c = seq.firreg %d clock %clk reset async %r0, %c0_i8 : i8
  %e = seq.firreg %d clock %clk reset sync %r1, %c0_i8 : i8
  %f = seq.firreg %d clock %clk reset sync %r0, %c1_i8 : i8
  hw.output %a, %b, %c, %e, %f : i8, i8, i8, i8, i8
}

// CHECK-LABEL: hw.module @enables(
// CHECK: hw.output %a, %b
hw.module @enables(in %clk : !seq.clock, in %e0 : i1, in %e1 : i1, in %d : i8, out x : i8, out y : i8) {
  %a = seq.firreg %0 clock %clk : i8
  %b = seq.firreg %1 clock %clk : i8
  %0 = comb.mux %e0, %d, %a : i8
  %1 = comb.mux %e1, %d, %b : i8
  hw.output %a, %b : i8, i8
}

// CHECK-LABEL: hw.module @swapped_difference(
// CHECK: hw.output %a, %b
hw.module @swapped_difference(in %clk : !seq.clock, in %d : i8, in %e : i8, out x : i8, out y : i8) {
  %0 = comb.sub %d, %e : i8
  %1 = comb.sub %e, %d : i8
  %a = seq.firreg %0 clock %clk : i8
  %b = seq.firreg %1 clock %clk : i8
  hw.output %a, %b : i8, i8
}

// CHECK-LABEL: hw.module @behind_black_boxes(
// CHECK: %a = seq.firreg %u.q clock %clk : i8
// CHECK-NEXT: %b = seq.firreg %v.q clock %clk : i8
// CHECK-NEXT: hw.output %a, %b
hw.module.extern @latch(in %en : i1, in %d : i8, out q : i8)
hw.module @behind_black_boxes(in %clk : !seq.clock, in %en : i1, in %d : i8, out x : i8, out y : i8) {
  %u.q = hw.instance "u" @latch(en: %en: i1, d: %d: i8) -> (q: i8)
  %v.q = hw.instance "v" @latch(en: %en: i1, d: %d: i8) -> (q: i8)
  %a = seq.firreg %u.q clock %clk : i8
  %b = seq.firreg %v.q clock %clk : i8
  hw.output %a, %b : i8, i8
}
