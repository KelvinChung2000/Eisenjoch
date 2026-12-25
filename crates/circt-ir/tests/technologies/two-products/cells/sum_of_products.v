module \$sum_of_products #(
	parameter [47:0] OUT_START = 0
) (
	input IN_REGS, OUT_REGS,
	input CLK, EN, RST,
	input signed [17:0] A, B, C, D,
	input signed [47:0] E,
	output signed [47:0] Y
);
	reg signed [17:0] a_held = 0, b_held = 0, c_held = 0, d_held = 0;
	reg signed [47:0] e_held = 0, y_held = OUT_START;
	wire signed [17:0] a = IN_REGS ? a_held : A;
	wire signed [17:0] b = IN_REGS ? b_held : B;
	wire signed [17:0] c = IN_REGS ? c_held : C;
	wire signed [17:0] d = IN_REGS ? d_held : D;
	wire signed [47:0] e = IN_REGS ? e_held : E;
	wire signed [47:0] sum = a * b + c * d + e;
	always @(posedge CLK)
		if (RST) begin
			a_held <= 0;
			b_held <= 0;
			c_held <= 0;
			d_held <= 0;
			e_held <= 0;
			y_held <= 0;
		end else if (EN) begin
			a_held <= A;
			b_held <= B;
			c_held <= C;
			d_held <= D;
			e_held <= E;
			y_held <= sum;
		end
	assign Y = OUT_REGS ? y_held : sum;
endmodule
