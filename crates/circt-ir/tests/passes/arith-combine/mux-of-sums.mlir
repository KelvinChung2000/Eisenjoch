// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @two_adders(
// CHECK-NEXT: [[AC:%.+]] = comb.mux %s, %a, %c : i8
// CHECK-NEXT: [[BD:%.+]] = comb.mux %s, %b, %d : i8
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[AC]], [[BD]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @two_adders(in %s : i1, in %a : i8, in %b : i8, in %c : i8, in %d : i8, out y : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.add %c, %d : i8
  %2 = comb.mux %s, %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @shared_operand(
// CHECK-NEXT: [[BC:%.+]] = comb.mux %s, %b, %c : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, [[BC]] : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]]
hw.module @shared_operand(in %s : i1, in %a : i8, in %b : i8, in %c : i8, out y : i8) {
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %a, %c : i8
  %2 = comb.mux %s, %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @add_or_subtract(
// CHECK:      [[SUBTRACT:%.+]] = comb.xor %s, %true : i1
// CHECK-NEXT: [[MASK:%.+]] = comb.replicate [[SUBTRACT]] : (i1) -> i8
// CHECK-NEXT: [[B:%.+]] = comb.xor %b, [[MASK]] : i8
// CHECK-NEXT: [[CARRY:%.+]] = comb.concat %c0_i7, [[SUBTRACT]] : i7, i1
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, [[CARRY]], [[B]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @add_or_subtract(in %s : i1, in %a : i8, in %b : i8, out y : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %s, %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @absolute_difference(
// CHECK:      [[LESS:%.+]] = comb.icmp ult %a, %b : i8
// CHECK-NEXT: [[MAX:%.+]] = comb.mux [[LESS]], %b, %a : i8
// CHECK-NEXT: [[MIN:%.+]] = comb.mux [[LESS]], %a, %b : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub [[MAX]], [[MIN]] : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]], %{{.+}}
hw.module @absolute_difference(in %a : i8, in %b : i8, out y : i8, out slow : i8) {
  %slow = comb.mul %a, %b, %b : i8
  %0 = comb.icmp ult %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.sub %a, %b : i8
  %3 = comb.mux %0, %1, %2 : i8
  hw.output %3, %slow : i8, i8
}

// CHECK-LABEL: hw.module @conditional_negation_takes_the_carry_from_a_constant(
// CHECK:      [[MASK:%.+]] = comb.replicate %s : (i1) -> i8
// CHECK-NEXT: [[A:%.+]] = comb.xor %a, [[MASK]] : i8
// CHECK-NEXT: [[OFFSET:%.+]] = comb.mux %s, %c2_i8, %c1_i8 : i8
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[OFFSET]], [[A]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @conditional_negation_takes_the_carry_from_a_constant(in %a : i8, in %s : i1, out y : i8) {
  %c1_i8 = hw.constant 1 : i8
  %0 = comb.sub %c1_i8, %a : i8
  %1 = comb.add %a, %c1_i8 : i8
  %2 = comb.mux %s, %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @conditional_sum(
// CHECK-NEXT: [[MASK:%.+]] = comb.replicate %s : (i1) -> i8
// CHECK-NEXT: [[B:%.+]] = comb.and %b, [[MASK]] : i8
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, [[B]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @conditional_sum(in %s : i1, in %a : i8, in %b : i8, out y : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.mux %s, %0, %a : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @mirrored_conditional_difference(
// CHECK:      [[SUBTRACT:%.+]] = comb.xor %s, %true : i1
// CHECK-NEXT: [[MASK:%.+]] = comb.replicate [[SUBTRACT]] : (i1) -> i8
// CHECK-NEXT: [[B:%.+]] = comb.and %b, [[MASK]] : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, [[B]] : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]]
hw.module @mirrored_conditional_difference(in %s : i1, in %a : i8, in %b : i8, out y : i8) {
  %0 = comb.sub %a, %b : i8
  %1 = comb.mux %s, %a, %0 : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @sum_with_another_use_stays(
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, %b : i8
// CHECK-NEXT: [[MUX:%.+]] = comb.mux %s, [[SUM]], %a : i8
// CHECK-NEXT: hw.output [[MUX]], [[SUM]]
hw.module @sum_with_another_use_stays(in %s : i1, in %a : i8, in %b : i8, out y : i8, out z : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.mux %s, %0, %a : i8
  hw.output %1, %0 : i8, i8
}

// CHECK-LABEL: hw.module @unrelated_arm_stays(
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, %b : i8
// CHECK-NEXT: [[MUX:%.+]] = comb.mux %s, [[SUM]], %c : i8
// CHECK-NEXT: hw.output [[MUX]]
hw.module @unrelated_arm_stays(in %s : i1, in %a : i8, in %b : i8, in %c : i8, out y : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.mux %s, %0, %c : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @two_state_needs_every_source(
// CHECK-NEXT: comb.mux bin %s, %b, %c : i8
// CHECK-NEXT: comb.add bin %a,
// CHECK-NEXT: comb.mux %s, %b, %c : i8
// CHECK-NEXT: comb.sub %a,
hw.module @two_state_needs_every_source(in %s : i1, in %a : i8, in %b : i8, in %c : i8, out y : i8, out z : i8) {
  %0 = comb.add bin %a, %b : i8
  %1 = comb.add bin %a, %c : i8
  %2 = comb.mux bin %s, %0, %1 : i8
  %3 = comb.sub %a, %b : i8
  %4 = comb.sub bin %a, %c : i8
  %5 = comb.mux bin %s, %3, %4 : i8
  hw.output %2, %5 : i8, i8
}
