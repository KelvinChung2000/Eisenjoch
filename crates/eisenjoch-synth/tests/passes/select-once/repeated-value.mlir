// RUN: opt --passes=select-once,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @two_values_in_four_places(
// CHECK-NEXT: %true = hw.constant true
// CHECK-NEXT: [[HIGH:%.+]] = comb.extract %i from 1 : (i2) -> i1
// CHECK-NEXT: [[LOW:%.+]] = comb.extract %i from 0 : (i2) -> i1
// CHECK-NEXT: [[SELECT:%.+]] = comb.xor [[HIGH]], [[LOW]], %true : i1
// CHECK-NEXT: [[VALUE:%.+]] = comb.mux [[SELECT]], %a, %b : i8
// CHECK-NEXT: hw.output [[VALUE]]
hw.module @two_values_in_four_places(in %i : i2, in %a : i8, in %b : i8, out y : i8) {
  %high = comb.extract %i from 1 : (i2) -> i1
  %low = comb.extract %i from 0 : (i2) -> i1
  %0 = comb.mux %low, %a, %b : i8
  %1 = comb.mux %low, %b, %a : i8
  %2 = comb.mux %high, %0, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @part_with_another_reader(
// CHECK-COUNT-3: comb.mux {{.*}} : i8
// CHECK-NOT: comb.mux
hw.module @part_with_another_reader(in %i : i2, in %a : i8, in %b : i8, out x : i8, out y : i8) {
  %high = comb.extract %i from 1 : (i2) -> i1
  %low = comb.extract %i from 0 : (i2) -> i1
  %0 = comb.mux %low, %a, %b : i8
  %1 = comb.mux %low, %b, %a : i8
  %2 = comb.mux %high, %0, %1 : i8
  hw.output %0, %2 : i8, i8
}
