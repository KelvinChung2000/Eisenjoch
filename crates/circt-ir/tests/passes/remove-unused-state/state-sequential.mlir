// RUN: opt --passes=remove-unused-state,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @register_that_holds_itself(
// CHECK-NOT: %dead
// CHECK: %live = seq.firreg
// CHECK-NOT: seq.firreg
hw.module @register_that_holds_itself(in %clk : !seq.clock, in %d : i4, in %e : i1, out q : i4) {
  %0 = comb.mux %e, %d, %dead : i4
  %dead = seq.firreg %0 clock %clk : i4
  %1 = comb.mux %e, %d, %live : i4
  %live = seq.firreg %1 clock %clk : i4
  hw.output %live : i4
}

// CHECK-LABEL: hw.module @memory_behind_a_dead_register(
// CHECK-NOT: %dead
// CHECK: %live = seq.firmem
// CHECK-NOT: seq.firreg
// CHECK: hw.output
hw.module @memory_behind_a_dead_register(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i4, in %e : i1, out q : i4) {
  %dead = seq.firmem 0, 1, old, port_order : <32 x 4>
  %0 = seq.firmem.read_port %dead[%r], clock %clk : <32 x 4>
  seq.firmem.write_port %dead[%w] = %d, clock %clk : <32 x 4>
  %1 = comb.mux %e, %0, %2 : i4
  %2 = seq.firreg %1 clock %clk : i4
  %live = seq.firmem 0, 1, old, port_order : <32 x 4>
  %3 = seq.firmem.read_port %live[%r], clock %clk : <32 x 4>
  seq.firmem.write_port %live[%w] = %d, clock %clk : <32 x 4>
  hw.output %3 : i4
}

hw.module.extern @leaf(in %a : i4)

// CHECK-LABEL: hw.module @register_of_an_instance(
// CHECK: %live = seq.firreg
hw.module @register_of_an_instance(in %clk : !seq.clock, in %d : i4) {
  %live = seq.firreg %d clock %clk : i4
  hw.instance "leaf" @leaf(a: %live: i4) -> ()
}

hw.module.extern @"$block"(in %a : i4, out x : i4, out y : i4)

// CHECK-LABEL: hw.module @generic_cells_in_a_dead_loop(
// CHECK-NOT: hw.instance "dead"
// CHECK: hw.instance "live"
// CHECK-NOT: hw.instance "dead"
hw.module @generic_cells_in_a_dead_loop(in %clk : !seq.clock, in %d : i4, out q : i4) {
  %dead.x, %dead.y = hw.instance "dead" @"$block"(a: %held: i4) -> (x: i4, y: i4)
  %held = seq.firreg %dead.y clock %clk : i4
  %live.x, %live.y = hw.instance "live" @"$block"(a: %d: i4) -> (x: i4, y: i4)
  hw.output %live.y : i4
}

// CHECK-LABEL: hw.module @generic_cell_behind_unread_bits(
// CHECK-NOT: hw.instance "dead"
// CHECK: hw.instance "live"
hw.module @generic_cell_behind_unread_bits(in %clk : !seq.clock, in %d : i4, out q : i4) {
  %dead.x, %dead.y = hw.instance "dead" @"$block"(a: %d: i4) -> (x: i4, y: i4)
  %live.x, %live.y = hw.instance "live" @"$block"(a: %d: i4) -> (x: i4, y: i4)
  %0 = comb.concat %dead.x, %live.x : i4, i4
  %1 = seq.firreg %0 clock %clk : i8
  %2 = comb.extract %1 from 0 : (i8) -> i4
  hw.output %2 : i4
}

hw.module.extern @eisenjoch_latch4(in %en : i1, in %d : i4, out q : i4)

// CHECK-LABEL: hw.module @latch_that_feeds_only_itself(
// CHECK-NOT: hw.instance "dead"
// CHECK: hw.instance "live"
// CHECK-NOT: hw.instance "dead"
hw.module @latch_that_feeds_only_itself(in %clk : !seq.clock, in %en : i1, in %d : i4, out q : i4) {
  %dead.q = hw.instance "dead" @eisenjoch_latch4(en: %en: i1, d: %held: i4) -> (q: i4)
  %held = seq.firreg %dead.q clock %clk : i4
  %live.q = hw.instance "live" @eisenjoch_latch4(en: %en: i1, d: %d: i4) -> (q: i4)
  hw.output %live.q : i4
}

// CHECK-LABEL: hw.module @unread_bits_of_a_register_and_a_latch(
// CHECK: %[[D:.*]] = comb.extract %d from 1 : (i4) -> i2
// CHECK: %[[Q:.*]] = hw.instance "held" @eisenjoch_latch2(en: %en: i1, d: %[[D]]: i2)
// CHECK: seq.firreg %[[Q]] clock %clk : i2
// CHECK-NOT: seq.firreg
hw.module @unread_bits_of_a_register_and_a_latch(in %clk : !seq.clock, in %en : i1, in %d : i4, out q : i2) {
  %held.q = hw.instance "held" @eisenjoch_latch4(en: %en: i1, d: %d: i4) -> (q: i4)
  %0 = seq.firreg %held.q clock %clk : i4
  %1 = comb.extract %0 from 1 : (i4) -> i2
  hw.output %1 : i2
}

// CHECK-LABEL: hw.module @bits_that_a_constant_part_of_a_word_decides(
// CHECK: seq.firreg {{.*}} : i1
// CHECK: seq.firreg {{.*}} : i3
// CHECK-NOT: seq.firreg
hw.module @bits_that_a_constant_part_of_a_word_decides(in %clk : !seq.clock, in %d : i4, in %m : i3, in %n : i1, out x : i4, out y : i4) {
  %c0_i3 = hw.constant 0 : i3
  %true = hw.constant true
  %cleared = seq.firreg %d clock %clk : i4
  %0 = comb.concat %c0_i3, %n : i3, i1
  %1 = comb.and %cleared, %0 : i4
  %set = seq.firreg %d clock %clk : i4
  %2 = comb.concat %m, %true : i3, i1
  %3 = comb.or %set, %2 : i4
  hw.output %1, %3 : i4, i4
}
