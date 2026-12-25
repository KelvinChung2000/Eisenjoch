module \$mul_12x9 #(
	parameter A_SIGNED = 0, B_SIGNED = 0, OUTPUT_REGS = 0
) (
	input CLK,
	input [11:0] A,
	input [8:0] B,
	input EN_OUT,
	output [20:0] Y
);
	wire signed [20:0] product = $signed({A_SIGNED & A[11], A}) * $signed({B_SIGNED & B[8], B});
	reg [20:0] held = 0;
	always @(posedge CLK)
		if (EN_OUT) held <= product;
	assign Y = OUTPUT_REGS ? held : product;
endmodule
