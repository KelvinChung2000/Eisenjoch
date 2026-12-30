// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @shared_gate(
// CHECK-DAG:  [[BOTH:%.+]] = comb.truth_table %a, %b -> [false, false, false, true]
// CHECK-DAG:  [[MUX:%.+]] = comb.truth_table %c, %s, %a, %b ->
// CHECK-NOT:  comb.truth_table
// CHECK:      hw.output [[MUX]], [[BOTH]] : i1, i1
hw.module @shared_gate(in %a : i1, in %b : i1, in %c : i1, in %s : i1, out y : i1, out z : i1) {
  %true = hw.constant true
  %0 = comb.and %a, %b : i1
  %1 = comb.or %0, %c : i1
  %2 = comb.mux %s, %1, %0 : i1
  %3 = comb.xor %2, %true : i1
  %4 = comb.and %b, %a : i1
  hw.output %3, %4 : i1, i1
}

// CHECK-LABEL: hw.module @equal_functions(
// CHECK:      [[BIT:%.+]] = comb.truth_table
// CHECK-NOT:  comb.truth_table
// CHECK:      hw.output [[BIT]], [[BIT]] : i1, i1
hw.module @equal_functions(in %a : i1, in %b : i1, in %c : i1, out y : i1, out z : i1) {
  %0 = comb.or %b, %c : i1
  %1 = comb.and %a, %0 : i1
  %2 = comb.and %a, %b : i1
  %3 = comb.and %a, %c : i1
  %4 = comb.or %2, %3 : i1
  hw.output %1, %4 : i1, i1
}
