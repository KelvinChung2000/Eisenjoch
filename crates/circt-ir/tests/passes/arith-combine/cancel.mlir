// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @shared_term(
// CHECK-NEXT: [[BD:%.+]] = comb.add %b, %d : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub [[BD]], %c : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]]
hw.module @shared_term(in %a : i8, in %b : i8, in %c : i8, in %d : i8, out y : i8) {
  %0 = comb.add %a, %b, %d : i8
  %1 = comb.add %c, %a : i8
  %2 = comb.sub %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @every_term(
// CHECK-NEXT: %c0_i8 = hw.constant 0 : i8
// CHECK-NEXT: hw.output %c0_i8
hw.module @every_term(in %a : i8, in %b : i8, out y : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.add %b, %a : i8
  %2 = comb.sub %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @difference_plus_its_subtrahend(
// CHECK-NEXT: hw.output %a
hw.module @difference_plus_its_subtrahend(in %a : i8, in %b : i8, out y : i8) {
  %0 = comb.sub %a, %b : i8
  %1 = comb.add %0, %b : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @sums_with_other_uses(
// CHECK-NEXT: comb.add %a, %b : i8
// CHECK-NEXT: comb.add %a, %c : i8
// CHECK-NEXT: comb.sub %b, %c : i8
hw.module @sums_with_other_uses(in %a : i8, in %b : i8, in %c : i8, out x : i8, out y : i8, out z : i8) {
  %0 = comb.add %a, %b : i8
  %1 = comb.add %a, %c : i8
  %2 = comb.sub %0, %1 : i8
  hw.output %0, %1, %2 : i8, i8, i8
}

// CHECK-LABEL: hw.module @more_adders_than_before_stays(
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, %b, %d, %e : i8
// CHECK-NEXT: comb.sub [[SUM]], %a : i8
hw.module @more_adders_than_before_stays(in %a : i8, in %b : i8, in %c : i8, in %d : i8, in %e : i8, out x : i8, out y : i8) {
  %0 = comb.add %a, %b, %d, %e : i8
  %1 = comb.sub %0, %a : i8
  hw.output %0, %1 : i8, i8
}
