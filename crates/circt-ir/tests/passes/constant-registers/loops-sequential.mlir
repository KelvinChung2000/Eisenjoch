// RUN: opt --passes=constant-registers,canonicalize %s | FileCheck %s

hw.module.extern @eisenjoch_latch3(in %en : i1, in %d : i3, out q : i3)
hw.module.extern @eisenjoch_latch4(in %en : i1, in %d : i4, out q : i4)
hw.module.extern @source(in %a : i1, out x : i1)

// CHECK-LABEL: hw.module @through_a_latch_and_a_register(
// CHECK: hw.instance "next" @eisenjoch_latch1(en: %en: i1, d: {{%.+}}: i1) -> (q: i1)
// CHECK: %mask = seq.firreg {{%.+}} clock %clk reset sync %rst, %true : i1
// CHECK: [[WORD:%.+]] = comb.concat %c0_i2, %mask : i2, i1
// CHECK: hw.output [[WORD]]
hw.module @through_a_latch_and_a_register(in %clk : !seq.clock, in %rst : i1, in %en : i1, in %clear : i3, out y : i3) {
  %c1_i3 = hw.constant 1 : i3
  %cleared = comb.and %mask, %clear : i3
  %next.q = hw.instance "next" @eisenjoch_latch3(en: %en: i1, d: %cleared: i3) -> (q: i3)
  %mask = seq.firreg %next.q clock %clk reset sync %rst, %c1_i3 : i3
  hw.output %mask : i3
}

// CHECK-LABEL: hw.module @latch_that_never_opens(
// CHECK-NEXT: %c0_i4 = hw.constant 0 : i4
// CHECK-NEXT: hw.output %c0_i4
hw.module @latch_that_never_opens(in %clk : !seq.clock, in %d : i4, out y : i4) {
  %c5_i4 = hw.constant 5 : i4
  %c0_i4 = hw.constant 0 : i4
  %opens = comb.icmp eq %state, %c5_i4 : i4
  %next = comb.mux %opens, %d, %c0_i4 : i4
  %state = seq.firreg %next clock %clk : i4
  %word.q = hw.instance "word" @eisenjoch_latch4(en: %opens: i1, d: %d: i4) -> (q: i4)
  hw.output %word.q : i4
}

// CHECK-LABEL: hw.module @two_registers_that_start_differently(
// CHECK: %a = seq.firreg
// CHECK: %b = seq.firreg
hw.module @two_registers_that_start_differently(in %clk : !seq.clock, out y : i1) {
  %a = seq.firreg %b clock %clk preset 1 : i1
  %b = seq.firreg %a clock %clk : i1
  hw.output %b : i1
}

// CHECK-LABEL: hw.module @loop_through_an_instance(
// CHECK: %held = seq.firreg
hw.module @loop_through_an_instance(in %clk : !seq.clock, out y : i1) {
  %source.x = hw.instance "source" @source(a: %held: i1) -> (x: i1)
  %held = seq.firreg %source.x clock %clk : i1
  hw.output %held : i1
}

// CHECK-LABEL: hw.module @loop_without_a_register(
// CHECK: %held = seq.firreg
hw.module @loop_without_a_register(in %clk : !seq.clock, in %d : i1, out y : i1) {
  %ring = comb.or %ring, %d : i1
  %held = seq.firreg %ring clock %clk : i1
  hw.output %held : i1
}

// CHECK-LABEL: hw.module @accumulators_that_never_leave_zero(
// CHECK-NOT: %product = seq.firreg
// CHECK-NOT: %difference = seq.firreg
// CHECK: %even = seq.firreg {{.*}} : i3
// CHECK: %count = seq.firreg {{.*}} : i4
hw.module @accumulators_that_never_leave_zero(in %clk : !seq.clock, in %d : i4, out w : i4, out x : i4, out y : i4, out z : i4) {
  %c1_i4 = hw.constant 1 : i4
  %c2_i4 = hw.constant 2 : i4
  %0 = comb.mul %product, %d : i4
  %1 = comb.add %product, %0 : i4
  %product = seq.firreg %1 clock %clk : i4
  %2 = comb.sub %difference, %0 : i4
  %difference = seq.firreg %2 clock %clk : i4
  %3 = comb.add %even, %c2_i4 : i4
  %even = seq.firreg %3 clock %clk : i4
  %4 = comb.add %count, %c1_i4 : i4
  %count = seq.firreg %4 clock %clk : i4
  hw.output %product, %difference, %even, %count : i4, i4, i4, i4
}
