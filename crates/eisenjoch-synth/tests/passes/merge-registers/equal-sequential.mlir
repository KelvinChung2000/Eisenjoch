// RUN: opt --passes=merge-registers,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @chain(
// CHECK-NEXT: %a = seq.firreg %d clock %clk
// CHECK-NEXT: %c = seq.firreg %a clock %clk
// CHECK-NEXT: hw.output %c, %c
hw.module @chain(in %clk : !seq.clock, in %d : i8, out x : i8, out y : i8) {
  %a = seq.firreg %d clock %clk : i8
  %b = seq.firreg %d clock %clk : i8
  %c = seq.firreg %a clock %clk : i8
  %e = seq.firreg %b clock %clk : i8
  hw.output %c, %e : i8, i8
}

// CHECK-LABEL: hw.module @chain_through_logic(
// CHECK-NEXT: %a = seq.firreg %d clock %clk
// CHECK-NEXT: %c = seq.firreg [[SUM:%.+]] clock %clk
// CHECK-NEXT: [[SUM]] = comb.add %a, %d : i8
// CHECK-NEXT: hw.output %c, %c
hw.module @chain_through_logic(in %clk : !seq.clock, in %d : i8, out x : i8, out y : i8) {
  %a = seq.firreg %d clock %clk : i8
  %b = seq.firreg %d clock %clk : i8
  %c = seq.firreg %0 clock %clk : i8
  %e = seq.firreg %1 clock %clk : i8
  %0 = comb.add %a, %d : i8
  %1 = comb.add %d, %b : i8
  hw.output %c, %e : i8, i8
}

// CHECK-LABEL: hw.module @enable(
// CHECK: %a = seq.firreg [[NEXT:%.+]] clock %clk reset async %rst, %c1_i8 preset 1
// CHECK-NOT: seq.firreg
// CHECK: [[NEXT]] = comb.mux %en, %d, %a : i8
// CHECK-NEXT: hw.output %a, %a
hw.module @enable(in %clk : !seq.clock, in %rst : i1, in %en : i1, in %d : i8, out x : i8, out y : i8) {
  %c1_i8 = hw.constant 1 : i8
  %a = seq.firreg %0 clock %clk reset async %rst, %c1_i8 preset 1 : i8
  %b = seq.firreg %1 clock %clk reset async %rst, %c1_i8 preset 1 : i8
  %0 = comb.mux %en, %d, %a : i8
  %1 = comb.mux %en, %d, %b : i8
  hw.output %a, %b : i8, i8
}

// CHECK-LABEL: hw.module @counters(
// CHECK: %a = seq.firreg
// CHECK-NOT: seq.firreg
// CHECK: hw.output %a, %a
hw.module @counters(in %clk : !seq.clock, in %d : i8, out x : i8, out y : i8) {
  %a = seq.firreg %0 clock %clk preset 0 : i8
  %b = seq.firreg %1 clock %clk preset 0 : i8
  %0 = comb.add %a, %d : i8
  %1 = comb.add %b, %d : i8
  hw.output %a, %b : i8, i8
}
