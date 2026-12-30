// RUN: opt --technology=../../technologies/xc7 --passes=techmap{map=cells} %s | FileCheck %s

hw.module.extern @"$flip_flop"<ASYNC: i1, RESET: i1, FALLING: i1, START: i1>(in %CLK : i1, in %EN : i1, in %RST : i1, in %D : i1, out Q : i1) attributes {verilogName = "$flip_flop"}
hw.module.extern @"$latch"<INVERTED: i1>(in %E : i1, in %D : i1, out Q : i1) attributes {verilogName = "$latch"}

// CHECK-LABEL: hw.module @asynchronous_clear(
// CHECK-NEXT: %state.Q = hw.instance "state" @FDCE<INIT: i1 = true>(C: %clk: i1, CE: %e: i1, CLR: %r: i1, D: %d: i1) -> (Q: i1)
// CHECK-NEXT: hw.output %state.Q
hw.module @asynchronous_clear(in %clk : i1, in %d : i1, in %e : i1, in %r : i1, out q : i1) {
  %0 = hw.instance "state" @"$flip_flop"<ASYNC: i1 = true, RESET: i1 = false, FALLING: i1 = false, START: i1 = true>(CLK: %clk: i1, EN: %e: i1, RST: %r: i1, D: %d: i1) -> (Q: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @falling_edge(
// CHECK: hw.instance "state" @FDSE_1<INIT: i1 = false>(C: %clk: i1, CE: %e: i1, D: %d: i1, S: %r: i1) -> (Q: i1)
hw.module @falling_edge(in %clk : i1, in %d : i1, in %e : i1, in %r : i1, out q : i1) {
  %0 = hw.instance "state" @"$flip_flop"<ASYNC: i1 = false, RESET: i1 = true, FALLING: i1 = true, START: i1 = false>(CLK: %clk: i1, EN: %e: i1, RST: %r: i1, D: %d: i1) -> (Q: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @open_while_low(
// CHECK: hw.instance "state" @LDCE<{{.*}}IS_G_INVERTED: i1 = true{{.*}}>(
hw.module @open_while_low(in %e : i1, in %d : i1, out q : i1) {
  %0 = hw.instance "state" @"$latch"<INVERTED: i1 = true>(E: %e: i1, D: %d: i1) -> (Q: i1)
  hw.output %0 : i1
}
