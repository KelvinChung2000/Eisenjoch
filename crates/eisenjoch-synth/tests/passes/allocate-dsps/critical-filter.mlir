// RUN: opt --technology=../../technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @filter(
// CHECK-DAG: [[B:%.+]] = comb.concat %false, %b : i1, i4
// CHECK-DAG: [[C:%.+]] = comb.concat %false, %c : i1, i4
// CHECK:     comb.add [[B]], [[C]] : i5
// CHECK-DAG: [[A:%.+]] = comb.concat %false, %a : i1, i4
// CHECK-DAG: [[D:%.+]] = comb.concat %false, %d : i1, i4
// CHECK:     comb.add [[A]], [[D]] : i5
hw.module @filter(in %a : i4, in %b : i4, in %c : i4, in %d : i4, out y : i14) {
  %c0_i10 = hw.constant 0 : i10
  %c45_i14 = hw.constant 45 : i14
  %c201_i14 = hw.constant 201 : i14
  %0 = comb.concat %c0_i10, %a : i10, i4
  %1 = comb.concat %c0_i10, %b : i10, i4
  %2 = comb.concat %c0_i10, %c : i10, i4
  %3 = comb.concat %c0_i10, %d : i10, i4
  %4 = comb.mul %0, %c45_i14 : i14
  %5 = comb.mul %1, %c201_i14 : i14
  %6 = comb.mul %2, %c201_i14 : i14
  %7 = comb.mul %3, %c45_i14 : i14
  %8 = comb.add %4, %5, %6, %7 : i14
  hw.output %8 : i14
}
