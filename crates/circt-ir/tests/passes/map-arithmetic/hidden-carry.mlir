// RUN: opt --technology=tests/technologies/logic-only --passes=map-arithmetic,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @carry_as_the_highest_bit(
// CHECK-COUNT-2: hw.instance "adder_0[
// CHECK:         [[TOP:%.+]].Y, {{.*}} = hw.instance "adder_0[2]" {{.*}}(A: %c0_i4: i4, B: %c0_i4: i4,
// CHECK-NOT:     hw.instance
// CHECK:         comb.extract [[TOP]].Y from 0 : (i4) -> i1
hw.module @carry_as_the_highest_bit(in %a : i8, in %b : i8, out y : i9) {
  %false = hw.constant false
  %0 = comb.concat %false, %a : i1, i8
  %1 = comb.concat %false, %b : i1, i8
  %2 = comb.add %0, %1 : i9
  hw.output %2 : i9
}

// CHECK-LABEL: hw.module @carry_inside_the_last_cell(
// CHECK-COUNT-3: hw.instance "adder_0[
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @carry_inside_the_last_cell(in %a : i10, in %b : i10, out x : i10, out y : i1) {
  %0 = comb.sub %a, %b : i10
  %1 = comb.icmp ult %a, %b : i10
  hw.output %0, %1 : i10, i1
}
