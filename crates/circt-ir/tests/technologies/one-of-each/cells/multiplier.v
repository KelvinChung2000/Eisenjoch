module \$multiplier (
	input HOLDS,
	input CLK, EN,
	input [15:0] A, B,
	output [31:0] Y
);
	wire [31:0] product = A * B;
	reg [31:0] held;
	always @(posedge CLK) if (EN) held <= product;
	assign Y = HOLDS ? held : product;
endmodule
