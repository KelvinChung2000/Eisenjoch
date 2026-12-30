// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @products(
// CHECK-NEXT: [[SUM:%.+]] = comb.add %a, %b : i4
// CHECK-NEXT: [[PRODUCT:%.+]] = comb.mul [[SUM]], %c : i4
// CHECK-NEXT: hw.output [[PRODUCT]]
hw.module @products(in %a : i4, in %b : i4, in %c : i4, out y : i4) {
  %0 = comb.mul %a, %c : i4
  %1 = comb.mul %c, %b : i4
  %2 = comb.add %0, %1 : i4
  hw.output %2 : i4
}

// CHECK-LABEL: hw.module @products_in_a_longer_sum(
// CHECK:      [[AE:%.+]] = comb.mul %a, %e : i4
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[AE]], %b : i4
// CHECK-NEXT: [[PRODUCT:%.+]] = comb.mul [[SUM]], %c : i4
// CHECK-NEXT: comb.sub %d, [[PRODUCT]] : i4
hw.module @products_in_a_longer_sum(in %a : i4, in %b : i4, in %c : i4, in %d : i4, in %e : i4, in %f : i64, in %g : i64, out y : i4, out slow : i64) {
  %p = comb.mul %f, %g : i64
  %q = comb.xor %p, %f : i64
  %slow = comb.mul %q, %g : i64
  %0 = comb.mul %a, %c, %e : i4
  %1 = comb.mul %b, %c : i4
  %2 = comb.sub %d, %0 : i4
  %3 = comb.sub %2, %1 : i4
  hw.output %3, %slow : i4, i64
}

// CHECK-LABEL: hw.module @product_with_another_use_stays(
// CHECK-NEXT: comb.mul %a, %c : i4
// CHECK-NEXT: comb.mul %b, %c : i4
// CHECK-NEXT: comb.add
hw.module @product_with_another_use_stays(in %a : i4, in %b : i4, in %c : i4, out y : i4, out z : i4) {
  %0 = comb.mul %a, %c : i4
  %1 = comb.mul %b, %c : i4
  %2 = comb.add %0, %1 : i4
  hw.output %2, %0 : i4, i4
}

// CHECK-LABEL: hw.module @shifts(
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, %b : i8
// CHECK-NEXT: [[SHIFTED:%.+]] = comb.shl [[DIFFERENCE]], %n : i8
// CHECK-NEXT: hw.output [[SHIFTED]]
hw.module @shifts(in %a : i8, in %b : i8, in %n : i8, out y : i8) {
  %0 = comb.shl %a, %n : i8
  %1 = comb.shl %b, %n : i8
  %2 = comb.sub %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @different_shifts_stay(
// CHECK-NEXT: comb.shl %a, %n : i8
// CHECK-NEXT: comb.shl %b, %m : i8
// CHECK-NEXT: comb.add
hw.module @different_shifts_stay(in %a : i8, in %b : i8, in %n : i8, in %m : i8, out y : i8) {
  %0 = comb.shl %a, %n : i8
  %1 = comb.shl %b, %m : i8
  %2 = comb.add %0, %1 : i8
  hw.output %2 : i8
}
