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
