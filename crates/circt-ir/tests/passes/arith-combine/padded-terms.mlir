// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @padded_products(
// CHECK-DAG:  [[A:%.+]] = comb.concat %c0_i12, %a : i12, i16
// CHECK-DAG:  [[B:%.+]] = comb.concat %c0_i12, %b : i12, i16
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[A]], [[B]] : i28
// CHECK-NEXT: [[PRODUCT:%.+]] = comb.mul [[SUM]], %c101_i28 : i28
// CHECK-NEXT: hw.output [[PRODUCT]], %{{.+}}
hw.module @padded_products(in %a : i16, in %b : i16, in %p : i48, in %q : i48, out y : i28, out slow : i48) {
  %slow = comb.mul %p, %q : i48
  %c0_i5 = hw.constant 0 : i5
  %c0_i7 = hw.constant 0 : i7
  %c101_i23 = hw.constant 101 : i23
  %0 = comb.concat %c0_i7, %a : i7, i16
  %1 = comb.concat %c0_i7, %b : i7, i16
  %2 = comb.mul %0, %c101_i23 : i23
  %3 = comb.mul %1, %c101_i23 : i23
  %4 = comb.concat %c0_i5, %2 : i5, i23
  %5 = comb.concat %c0_i5, %3 : i5, i23
  %6 = comb.add %4, %5 : i28
  hw.output %6, %slow : i28, i48
}

// CHECK-LABEL: hw.module @products_of_different_widths(
// CHECK-DAG:  [[A:%.+]] = comb.concat %c0_i8, %a : i8, i4
// CHECK-DAG:  [[B:%.+]] = comb.concat %c0_i6, %b : i6, i6
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[A]], [[B]] : i12
// CHECK-NEXT: [[C:%.+]] = comb.concat %c0_i8, %c : i8, i4
// CHECK-NEXT: [[PRODUCT:%.+]] = comb.mul [[SUM]], [[C]] : i12
// CHECK-NEXT: hw.output [[PRODUCT]]
hw.module @products_of_different_widths(in %a : i4, in %b : i6, in %c : i4, out y : i12) {
  %c0_i2 = hw.constant 0 : i2
  %c0_i4 = hw.constant 0 : i4
  %c0_i6 = hw.constant 0 : i6
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.concat %c0_i4, %c : i4, i4
  %2 = comb.mul %0, %1 : i8
  %3 = comb.concat %c0_i4, %b : i4, i6
  %4 = comb.concat %c0_i6, %c : i6, i4
  %5 = comb.mul %3, %4 : i10
  %6 = comb.concat %c0_i4, %2 : i4, i8
  %7 = comb.concat %c0_i2, %5 : i2, i10
  %8 = comb.add %6, %7 : i12
  hw.output %8 : i12
}

// CHECK-LABEL: hw.module @sign_extended_products(
// CHECK-DAG:  [[A:%.+]] = comb.concat {{.+}}, %a : i8, i4
// CHECK-DAG:  [[B:%.+]] = comb.concat {{.+}}, %b : i8, i4
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub [[A]], [[B]] : i12
// CHECK:      [[C:%.+]] = comb.concat {{.+}}, %c : i8, i4
// CHECK-NEXT: [[PRODUCT:%.+]] = comb.mul [[DIFFERENCE]], [[C]] : i12
// CHECK-NEXT: hw.output [[PRODUCT]]
hw.module @sign_extended_products(in %a : i4, in %b : i4, in %c : i4, out y : i12) {
  %0 = comb.extract %a from 3 : (i4) -> i1
  %1 = comb.replicate %0 : (i1) -> i4
  %2 = comb.concat %1, %a : i4, i4
  %3 = comb.extract %b from 3 : (i4) -> i1
  %4 = comb.replicate %3 : (i1) -> i4
  %5 = comb.concat %4, %b : i4, i4
  %6 = comb.extract %c from 3 : (i4) -> i1
  %7 = comb.replicate %6 : (i1) -> i4
  %8 = comb.concat %7, %c : i4, i4
  %9 = comb.mul %2, %8 : i8
  %10 = comb.mul %5, %8 : i8
  %11 = comb.extract %9 from 7 : (i8) -> i1
  %12 = comb.replicate %11 : (i1) -> i4
  %13 = comb.concat %12, %9 : i4, i8
  %14 = comb.extract %10 from 7 : (i8) -> i1
  %15 = comb.replicate %14 : (i1) -> i4
  %16 = comb.concat %15, %10 : i4, i8
  %17 = comb.sub %13, %16 : i12
  hw.output %17 : i12
}

// CHECK-LABEL: hw.module @product_that_overflows_stays(
// CHECK-COUNT-2: comb.mul {{.+}} : i8
// CHECK:      comb.add
hw.module @product_that_overflows_stays(in %a : i6, in %b : i6, in %c : i4, out y : i12) {
  %c0_i2 = hw.constant 0 : i2
  %c0_i4 = hw.constant 0 : i4
  %0 = comb.concat %c0_i2, %a : i2, i6
  %1 = comb.concat %c0_i2, %b : i2, i6
  %2 = comb.concat %c0_i4, %c : i4, i4
  %3 = comb.mul %0, %2 : i8
  %4 = comb.mul %1, %2 : i8
  %5 = comb.concat %c0_i4, %3 : i4, i8
  %6 = comb.concat %c0_i4, %4 : i4, i8
  %7 = comb.add %5, %6 : i12
  hw.output %7 : i12
}

// CHECK-LABEL: hw.module @unsigned_product_under_sign_extension_stays(
// CHECK-COUNT-2: comb.mul {{.+}} : i8
// CHECK:      comb.add
hw.module @unsigned_product_under_sign_extension_stays(in %a : i4, in %b : i4, in %c : i4, out y : i12) {
  %c0_i4 = hw.constant 0 : i4
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.concat %c0_i4, %b : i4, i4
  %2 = comb.concat %c0_i4, %c : i4, i4
  %3 = comb.mul %0, %2 : i8
  %4 = comb.mul %1, %2 : i8
  %5 = comb.extract %3 from 7 : (i8) -> i1
  %6 = comb.replicate %5 : (i1) -> i4
  %7 = comb.concat %6, %3 : i4, i8
  %8 = comb.extract %4 from 7 : (i8) -> i1
  %9 = comb.replicate %8 : (i1) -> i4
  %10 = comb.concat %9, %4 : i4, i8
  %11 = comb.add %7, %10 : i12
  hw.output %11 : i12
}

// CHECK-LABEL: hw.module @padded_shifts(
// CHECK:      [[SUM:%.+]] = comb.add {{.+}} : i12
// CHECK-NEXT: [[N:%.+]] = comb.concat %c0_i10, %n : i10, i2
// CHECK-NEXT: [[SHIFTED:%.+]] = comb.shl [[SUM]], [[N]] : i12
// CHECK-NEXT: hw.output [[SHIFTED]]
hw.module @padded_shifts(in %a : i4, in %b : i4, in %n : i2, out y : i12, out slow : i12) {
  %c0_i4 = hw.constant 0 : i4
  %c0_i8 = hw.constant 0 : i8
  %wide = comb.concat %c0_i8, %a : i8, i4
  %slow = comb.mul %wide, %wide : i12
  %c0_i6 = hw.constant 0 : i6
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.concat %c0_i4, %b : i4, i4
  %2 = comb.concat %c0_i6, %n : i6, i2
  %3 = comb.shl %0, %2 : i8
  %4 = comb.shl %1, %2 : i8
  %5 = comb.concat %c0_i4, %3 : i4, i8
  %6 = comb.concat %c0_i4, %4 : i4, i8
  %7 = comb.add %5, %6 : i12
  hw.output %7, %slow : i12, i12
}

// CHECK-LABEL: hw.module @padded_terms_cancel(
// CHECK:      [[B:%.+]] = comb.concat %c0_i4, %b : i4, i4
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub [[B]], %c : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]]
hw.module @padded_terms_cancel(in %a : i4, in %b : i4, in %c : i8, out y : i8) {
  %false = hw.constant false
  %c0_i3 = hw.constant 0 : i3
  %c0_i4 = hw.constant 0 : i4
  %0 = comb.concat %false, %a : i1, i4
  %1 = comb.concat %false, %b : i1, i4
  %2 = comb.add %0, %1 : i5
  %3 = comb.concat %c0_i3, %2 : i3, i5
  %4 = comb.concat %c0_i4, %a : i4, i4
  %5 = comb.add %4, %c : i8
  %6 = comb.sub %3, %5 : i8
  hw.output %6 : i8
}

// CHECK-LABEL: hw.module @padded_sum_in_a_mux(
// CHECK-DAG:  [[A:%.+]] = comb.concat %c0_i2, %a : i2, i6
// CHECK-DAG:  [[B:%.+]] = comb.concat %c0_i2, %b : i2, i6
// CHECK-NEXT: [[MUX:%.+]] = comb.mux %s, [[B]], %c : i8
// CHECK-NEXT: [[SUM:%.+]] = comb.add [[A]], [[MUX]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @padded_sum_in_a_mux(in %a : i6, in %b : i6, in %c : i8, in %s : i1, out y : i8) {
  %false = hw.constant false
  %c0_i2 = hw.constant 0 : i2
  %0 = comb.concat %false, %a : i1, i6
  %1 = comb.concat %false, %b : i1, i6
  %2 = comb.add %0, %1 : i7
  %3 = comb.concat %false, %2 : i1, i7
  %4 = comb.concat %c0_i2, %a : i2, i6
  %5 = comb.add %4, %c : i8
  %6 = comb.mux %s, %3, %5 : i8
  hw.output %6 : i8
}
