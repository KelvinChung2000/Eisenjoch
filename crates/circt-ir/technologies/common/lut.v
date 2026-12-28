/// A table with an entry for each value of `A`.
module \$lut #(
	parameter WIDTH = 1,
	parameter [(1 << WIDTH)-1:0] LUT = 0
) (
	input [WIDTH-1:0] A,
	output Y
);
	assign Y = LUT[A];
endmodule
