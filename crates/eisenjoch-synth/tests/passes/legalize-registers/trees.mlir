// RUN: opt --technology=../../technologies/xc7 --passes=legalize-registers,canonicalize,cse %s | FileCheck %s

// An arm deep in the muxes holds the bit, so the enable is `a or b`.
// CHECK-LABEL: hw.module @deep_hold(
// CHECK-DAG: [[DATA:%.+]] = comb.mux %a, %d, %e : i1
// CHECK-DAG: [[ENABLE:%.+]] = comb.or %a, %b : i1
// CHECK: hw.instance "r" @"$flip_flop"<FALLING: i1 = false, ASYNC: i1 = false, RESET: i1 = false, START: i1 = false>(CLK: %{{.+}}: i1, EN: [[ENABLE]]: i1, RST: %false: i1, D: [[DATA]]: i1)
hw.module @deep_hold(in %clk : !seq.clock, in %a : i1, in %b : i1, in %d : i1, in %e : i1, out q : i1) {
  %0 = comb.mux %b, %e, %r : i1
  %1 = comb.mux %a, %d, %0 : i1
  %r = seq.firreg %1 clock %clk : i1
  hw.output %r : i1
}

// Something else reads the inner mux, so it stays.
// CHECK-LABEL: hw.module @shared_mux(
// CHECK: [[INNER:%.+]] = comb.mux %b, %e, [[Q:%.+]] : i1
// CHECK: [[DATA:%.+]] = comb.mux %a, %d, [[INNER]] : i1
// CHECK: hw.instance "r" @"$flip_flop"<FALLING: i1 = false, ASYNC: i1 = false, RESET: i1 = false, START: i1 = false>(CLK: %{{.+}}: i1, EN: %true: i1, RST: %false: i1, D: [[DATA]]: i1)
hw.module @shared_mux(in %clk : !seq.clock, in %a : i1, in %b : i1, in %d : i1, in %e : i1, out q : i1, out m : i1) {
  %0 = comb.mux %b, %e, %r : i1
  %1 = comb.mux %a, %d, %0 : i1
  %r = seq.firreg %1 clock %clk : i1
  hw.output %r, %0 : i1, i1
}
