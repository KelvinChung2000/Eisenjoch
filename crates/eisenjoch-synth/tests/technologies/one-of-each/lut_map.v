module \$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y);
	function [15:0] with_unused_inputs(input [15:0] narrow);
		integer place;
		for (place = 0; place < 16; place = place + 1)
			with_unused_inputs[place] = narrow[place >> (4 - WIDTH)];
	endfunction

	wire [3:0] I = {A, {4 - WIDTH{1'b0}}};
	LUT4 #(.INIT(with_unused_inputs(LUT))) _TECHMAP_REPLACE_ (
		.O(Y), .I0(I[0]), .I1(I[1]), .I2(I[2]), .I3(I[3])
	);
endmodule
