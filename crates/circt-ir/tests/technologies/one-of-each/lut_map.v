module \$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y);
	wire [3:0] I = A;
	LUT4 #(.INIT({16 >> WIDTH{LUT[(1 << WIDTH)-1:0]}})) _TECHMAP_REPLACE_ (
		.O(Y), .I0(I[0]), .I1(I[1]), .I2(I[2]), .I3(I[3])
	);
endmodule
